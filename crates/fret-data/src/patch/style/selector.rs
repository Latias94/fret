mod syntax;

use std::hash::BuildHasher;

use fret_core::PseudoState;
use rustc_hash::FxBuildHasher;
use smol_str::{SmolStr, format_smolstr};

use super::{NodeStyleState, RuntimeAttrs};
use crate::blueprint::{BlueprintEntry as Entry, BlueprintNode as Node};
use crate::patch::expand::{PropertyWinner, selector_key};
use crate::value::UiValue;

type Attribute = (SmolStr, Option<AttributeValue>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AttributeValue {
    #[cfg(feature = "source")]
    Value(UiValue),
    #[cfg(feature = "source")]
    Label(SmolStr),
}

impl AttributeValue {
    pub(super) fn label(&self) -> Option<&str> {
        match *self {
            #[cfg(feature = "source")]
            Self::Value(ref value) => value.as_str(),
            #[cfg(feature = "source")]
            Self::Label(ref label) => Some(label),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
/// Specificity tier within a source and cascade layer.
pub enum CascadeTier {
    /// The unrefined selector tier.
    Base,
    /// The tier for a selector refined by an additional predicate.
    Refined,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// A compiled single-node selector and its matched alternatives.
pub struct Selector {
    pub(super) positive: Compound,
    excluded: Vec<Compound>,
    matcher: Box<syntax::Matcher>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Compound {
    pub(super) tag: SmolStr,
    pub(super) parts: Vec<(bool, SmolStr)>,
    pub(super) attrs: Vec<Attribute>,
    facts: Vec<(crate::lowering::types::FactId, Option<AttributeValue>)>,
    class_bits: u64,
    rtl: bool,
    states: PseudoState,
}

#[derive(PartialEq, Eq)]
pub(super) enum IndexKey<'a> {
    Id(&'a SmolStr),
    Class(&'a SmolStr),
    Tag(&'a SmolStr),
    Endpoint(&'a SmolStr),
    Universal,
}

impl Selector {
    pub(super) fn arms(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.matcher.alternatives)
    }

    pub(super) fn index_keys(&self) -> impl Iterator<Item = IndexKey<'_>> {
        self.arms().flat_map(|arm| {
            let positive = &arm.positive;
            let direct = arm
                .matcher
                .endpoint
                .as_ref()
                .map(|(_, name)| IndexKey::Endpoint(name))
                .or_else(|| positive.index_key());
            let alternatives = direct
                .is_none()
                .then(|| {
                    arm.matcher
                        .included
                        .iter()
                        .find(|group| group.iter().all(|item| item.index_key().is_some()))
                })
                .flatten();
            let single = alternatives
                .is_none()
                .then(|| direct.unwrap_or(IndexKey::Universal));
            single.into_iter().chain(
                alternatives
                    .into_iter()
                    .flatten()
                    .filter_map(Compound::index_key),
            )
        })
    }

    pub(super) fn uses_own_handle(&self) -> bool {
        self.endpoint()
            .is_some_and(|(component, _)| component.starts_with('&'))
            || self
                .own_compounds()
                .any(|compound| compound.parts.iter().any(|(id, _)| *id))
    }

    pub(in crate::patch) fn tag(&self) -> &SmolStr {
        &self.matcher.common_tag
    }

    pub(super) fn potentially_matches(&self, tag: &str, node: &NodeStyleState) -> bool {
        self.arms()
            .any(|arm| arm.arm_potentially_matches(tag, node, false))
    }

    pub(in crate::patch) fn admits_visual(
        &self,
        tag: &str,
        node: &NodeStyleState,
        dynamic_classes: bool,
    ) -> bool {
        if self.endpoint().is_some_and(|(component, name)| {
            !node
                .endpoints
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|endpoint| endpoint.component == component && endpoint.name == name)
        }) {
            return false;
        }
        let selector = &self.positive;
        (selector.tag.is_empty() || selector.tag == tag)
            && selector.parts.iter().all(|(id, name)| {
                if *id {
                    node.selector_id.as_ref() == Some(name)
                } else {
                    dynamic_classes || node.classes.contains(name)
                }
            })
    }

    fn arm_potentially_matches(
        &self,
        tag: &str,
        node: &NodeStyleState,
        match_direction: bool,
    ) -> bool {
        if self
            .matcher
            .endpoint
            .as_ref()
            .is_some_and(|(component, name)| {
                !node
                    .endpoints
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|endpoint| endpoint.component == *component && endpoint.name == *name)
            })
            || self.matcher.included.iter().any(|group| {
                !group
                    .iter()
                    .any(|arm| arm.matches_static(tag, node, match_direction))
            })
        {
            return false;
        }
        self.positive.matches_static(tag, node, match_direction)
            && !self.excluded.iter().any(|exclude| {
                (match_direction || !exclude.rtl)
                    && !exclude.is_dynamic()
                    && exclude.matches_static(tag, node, match_direction)
            })
    }

    fn arm_matches_dynamic(
        &self,
        tag: &str,
        node: &NodeStyleState,
        runtime: &impl Fn(&str, Option<&AttributeValue>) -> bool,
    ) -> bool {
        self.positive.matches_state(node, runtime)
            && !self.excluded.iter().any(|exclude| {
                exclude.matches_static(tag, node, true) && exclude.matches_state(node, runtime)
            })
            && self.matcher.included.iter().all(|group| {
                group.iter().any(|arm| {
                    arm.matches_static(tag, node, true) && arm.matches_state(node, runtime)
                })
            })
    }

    pub(super) fn matching_tier(
        &self,
        tag: &str,
        node: &NodeStyleState,
        runtime: RuntimeAttrs<'_>,
    ) -> Option<CascadeTier> {
        self.matching_tier_with(tag, node, |name, expected| {
            runtime.is_some_and(|(tree, id)| match expected {
                None => tree.state_attr_matches(id, name, None),
                Some(expected) => runtime_attribute_value(name, expected)
                    .is_some_and(|text| tree.state_attr_matches(id, name, Some(text))),
            })
        })
    }

    pub(super) fn matching_tier_with(
        &self,
        tag: &str,
        node: &NodeStyleState,
        runtime: impl Fn(&str, Option<&AttributeValue>) -> bool,
    ) -> Option<CascadeTier> {
        self.arms()
            .filter(|arm| {
                arm.arm_potentially_matches(tag, node, true)
                    && arm.arm_matches_dynamic(tag, node, &runtime)
            })
            .map(|arm| arm.matcher.tier)
            .max()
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

    #[cfg(feature = "source")]
    pub(super) fn fact_values(
        &self,
        id: crate::lowering::types::FactId,
    ) -> impl Iterator<Item = &AttributeValue> {
        self.compounds()
            .flat_map(|compound| &compound.facts)
            .filter_map(move |(fact, value)| (*fact == id).then_some(value.as_ref()).flatten())
    }

    pub(super) fn uses_fact(&self, id: crate::lowering::types::FactId) -> bool {
        self.compounds()
            .any(|compound| compound.facts.iter().any(|(fact, _)| *fact == id))
    }

    pub(super) fn uses_class(&self, key: &str) -> bool {
        self.compounds()
            .any(|compound| compound.parts.iter().any(|(id, name)| !id && name == key))
    }

    fn compounds(&self) -> impl Iterator<Item = &Compound> {
        self.arms().flat_map(Self::own_compounds)
    }

    fn own_compounds(&self) -> impl Iterator<Item = &Compound> {
        std::iter::once(&self.positive)
            .chain(&self.excluded)
            .chain(self.matcher.included.iter().flatten())
    }

    /// Dynamic values and runtime state may make any predicate on that property match.
    pub(in crate::patch) fn could_match<T>(
        &self,
        node: &Node,
        properties: &[PropertyWinner<'_, T>],
    ) -> bool {
        self.arms().any(|arm| {
            arm.compound_could_match(&arm.positive, node, properties)
                && arm.matcher.endpoint.is_none()
                && arm.matcher.included.iter().all(|group| {
                    group
                        .iter()
                        .any(|compound| arm.compound_could_match(compound, node, properties))
                })
        })
    }

    fn compound_could_match<T>(
        &self,
        selector: &Compound,
        node: &Node,
        properties: &[PropertyWinner<'_, T>],
    ) -> bool {
        if !selector.tag.is_empty() && selector.tag != node.tag {
            return false;
        }
        let property = |name: &str| {
            properties
                .iter()
                .find_map(|(field, _, entry, _)| (*field == name).then_some(*entry))
        };
        let field_matches = |entry: &Entry, expected: Option<&AttributeValue>| match &entry.value {
            crate::PropExpr::Literal(value) => attr_matches(value, expected),
            _ => true,
        };
        let class_matches = |entry: &Entry, name: &str| match &entry.value {
            crate::PropExpr::Literal(value) => value
                .as_str()
                .is_some_and(|classes| classes.split_whitespace().any(|class| class == name)),
            _ => true,
        };
        selector.parts.iter().all(|(id, name)| {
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
                || property(name).is_some_and(|entry| field_matches(entry, expected.as_ref()))
        })
    }
}

impl Compound {
    fn index_key(&self) -> Option<IndexKey<'_>> {
        if let Some((_, name)) = self.parts.iter().find(|(id, _)| *id) {
            return Some(IndexKey::Id(name));
        }
        if let Some((_, name)) = self.parts.first() {
            return Some(IndexKey::Class(name));
        }
        (!self.tag.is_empty()).then_some(IndexKey::Tag(&self.tag))
    }

    fn is_dynamic(&self) -> bool {
        !self.states.is_empty() || self.attrs.iter().any(|(name, _)| runtime_attr(name))
    }

    fn matches_static(&self, tag: &str, node: &NodeStyleState, match_direction: bool) -> bool {
        (self.tag.is_empty() || self.tag == tag)
            && (!match_direction || !self.rtl || node.rtl)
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
                .all(|attr| runtime_attr(&attr.0) || self.authored_attr(node, attr))
            && self.facts.iter().all(|(id, expected)| {
                node.facts
                    .as_ref()
                    .and_then(|facts| facts.get(id))
                    .is_some_and(|value| attr_matches(value, expected.as_ref()))
            })
    }

    fn matches_state(
        &self,
        node: &NodeStyleState,
        runtime: &impl Fn(&str, Option<&AttributeValue>) -> bool,
    ) -> bool {
        node.pseudo.contains(self.states)
            && self.attrs.iter().all(|attr @ (name, expected)| {
                !runtime_attr(name)
                    || self.authored_attr(node, attr)
                    || runtime(name, expected.as_ref())
            })
    }

    fn authored_attr(&self, node: &NodeStyleState, (name, expected): &Attribute) -> bool {
        !name.starts_with("data-visual-")
            && node
                .attrs
                .iter()
                .any(|(attr, value)| attr == name && attr_matches(value, expected.as_ref()))
    }
}

pub(super) fn runtime_attr(name: &str) -> bool {
    name.starts_with("data-")
}

pub(super) fn runtime_attribute_value<'a>(
    _name: &str,
    expected: &'a AttributeValue,
) -> Option<&'a str> {
    match *expected {
        #[cfg(feature = "source")]
        AttributeValue::Value(ref value) => syntax::runtime_value(_name, value),
        #[cfg(feature = "source")]
        AttributeValue::Label(ref label) => Some(label),
    }
}

fn attr_matches(_value: &UiValue, expected: Option<&AttributeValue>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    match *expected {
        #[cfg(feature = "source")]
        AttributeValue::Value(ref expected) => syntax::scalar_eq(_value, expected),
        #[cfg(feature = "source")]
        AttributeValue::Label(ref label) => match _value {
            UiValue::Str(value) => value.as_ref() == label.as_str(),
            UiValue::Object(fields) => fields.len() == 1 && fields.contains_key(label.as_str()),
            _ => false,
        },
    }
}

pub(super) fn class_bit(name: &str) -> u64 {
    1 << (FxBuildHasher.hash_one(name) & 63)
}

#[cfg(feature = "source")]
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
