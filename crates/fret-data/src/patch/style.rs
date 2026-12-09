mod gpu;
mod link;
mod selector;
mod text_effect;

use std::{cell::RefCell, iter::successors, ops::Range, sync::Arc};

use fret_core::behaviors::MaterialParam;
use fret_core::layout::{InlineEdgePrecedence, LayoutDirection, Length, Overflow};
use fret_core::text::{TextDirection, TextStyle};
use fret_core::{ChangeSource, NodeId, NodeKind, NodeStyle, PseudoState, SeatId, TreeId, UiTree};
use fret_render::{TextureFit, UvRect};
use rustc_hash::{FxHashMap, FxHashSet};
use selector::{AttributeValue, IndexKey, class_bit, runtime_attr};
pub use selector::{CascadeTier, Selector};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::reconcile::ActiveProps;
use super::{
    CompiledModule, CustomPropSpec, CustomTagSpec, MountedNode, NodeStyleState, Property,
    PropertyValue, canonical_property, is_text_tag,
};
use crate::asset::Visibility;
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, SourceSpan, SpanCheck,
    UiBlueprint, fail, invalid, literal_string,
};
use crate::expr::{CompiledExpr as Expr, NodeMetrics};
use crate::macros::{accessors, data_records};
use crate::motion::{
    Effect, Effects, Keyframes, TRANSFORM_PROPERTIES, animation_delay, authored_spatial_scalar,
    authored_transform_number,
};
use crate::sandbox::{Checked, SandboxLimit};
use crate::schema::{edge_targets, property_kind, replacement_for};
use crate::store::{BindingExpr, DataStore, MountToken};
use crate::value::{PathId, UiValue, ValueKind, is_system_token};
use UiValue::{I64, Null};

pub(super) type RuntimeAttrs<'a> = Option<(&'a UiTree, NodeId)>;

pub(in crate::patch) fn selector_variants(selector: &str) -> Option<Vec<(String, Option<String>)>> {
    Some(
        Selector::from_text(selector)
            .ok()?
            .positive
            .attrs
            .into_iter()
            .map(|(name, value)| {
                let value = value.and_then(|value| match value {
                    AttributeValue::Value(value) => value.as_str().map(str::to_owned),
                    AttributeValue::Label(label) => Some(label.to_string()),
                });
                (name.to_string(), value)
            })
            .collect(),
    )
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
    state.facts = None;
    state.caller_class = None;
    for Property(name, value, source) in props {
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
        if let Some(name) = name.strip_prefix("@fact:") {
            if let PropertyValue::Bound(expr) = value
                && expr
                    .dependencies()
                    .any(|path| store.is_diagnostic_redacted(path))
            {
                continue;
            }
            if let Some((id, ty)) =
                source.and_then(|span| program.type_tables.fact(span.file_id, name))
            {
                let value = evaluate(store);
                if program.type_tables.check_fact_selector(ty, &value, false) {
                    Arc::make_mut(state.facts.get_or_insert_with(Arc::default)).insert(id, value);
                }
            }
            continue;
        }
        match name.as_str() {
            "class" | "@caller-class" => {
                if let UiValue::Str(text) = evaluate(store) {
                    state.add_classes(&text);
                    if name == "@caller-class" {
                        state.caller_class = Some(match state.caller_class.take() {
                            Some(previous) => format!("{previous} {text}").into(),
                            None => text,
                        });
                    }
                }
            }
            name if name.starts_with("class:") => {
                if evaluate(store) == UiValue::Bool(true) {
                    state.add_classes(&name[6..]);
                }
            }
            "part" => state.part = evaluate(store).as_str().map(SmolStr::new),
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

/// Follows the physical layout tree and stops propagation where the direction is unchanged.
pub(super) fn direction_changes(
    tree: &UiTree,
    nodes: &SparseSecondaryMap<NodeId, MountedNode>,
    root: NodeId,
    (previous, current): (bool, bool),
    configured: impl Iterator<Item = NodeId>,
) -> FxHashMap<NodeId, bool> {
    let mut changed = FxHashMap::default();
    let mut work = SmallVec::<[(NodeId, bool); 16]>::new();
    let seeds = (previous != current)
        .then(|| {
            tree.children(root)
                .iter()
                .copied()
                .filter(|&child| tree.layout_parent(child) == Some(root))
        })
        .into_iter()
        .flatten()
        .chain(configured);
    for id in seeds {
        if !nodes.contains_key(id) || changed.contains_key(&id) {
            continue;
        }
        let rtl = inherited_rtl(tree, Some(id), tree.root_direction().is_rtl());
        work.push((id, rtl));
        while let Some((id, rtl)) = work.pop() {
            let Some(node) = nodes.get(id) else { continue };
            if node.style.rtl == rtl || changed.insert(id, rtl).is_some() {
                continue;
            }
            work.extend(
                tree.children(id)
                    .iter()
                    .copied()
                    .filter(|&child| {
                        nodes.contains_key(child) && tree.layout_parent(child) == Some(id)
                    })
                    .map(|child| (child, direction_override(tree, child).unwrap_or(rtl))),
            );
        }
    }
    changed
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct StyleRules {
    pub(super) props: Vec<Property>,
    conditions: Vec<RuleCondition>,
}

#[derive(Debug, PartialEq, Eq)]
struct RuleCondition {
    selector: Arc<Selector>,
    range: Range<usize>,
    matches: bool,
    cascade: CascadeCondition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CascadeCondition {
    layer: usize,
    class: SourceClass,
    order: (usize, usize),
    tier: Option<CascadeTier>,
    selector_text: SmolStr,
    layer_name: Option<SmolStr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SourceClass {
    Shared,
    Local,
    Instance,
}

impl StyleRules {
    pub(super) fn direction<'a>(&'a self, inline: &'a [Property]) -> Option<&'a Property> {
        inline
            .iter()
            .rfind(|Property(name, ..)| name == "direction")
            .or_else(|| {
                self.props
                    .iter()
                    .enumerate()
                    .rfind(|(index, Property(name, ..))| {
                        name == "direction" && self.applies(*index)
                    })
                    .map(|(_, property)| property)
            })
    }

    pub(super) fn track(
        &mut self,
        start: usize,
        rule: &Rule,
        selector: Arc<Selector>,
        tag: &str,
        state: &NodeStyleState,
        runtime: RuntimeAttrs<'_>,
    ) {
        if start == self.props.len() {
            return;
        }
        let tier = selector.matching_tier(tag, state, runtime);
        self.conditions.push(RuleCondition {
            selector,
            range: start..self.props.len(),
            matches: tier.is_some(),
            cascade: CascadeCondition {
                layer: rule.layer,
                class: rule.class,
                order: rule.order.unwrap_or((0, self.conditions.len())),
                tier,
                selector_text: rule.selector_text.clone(),
                layer_name: rule.layer_name.clone(),
            },
        });
    }

    pub(super) fn finish(&mut self, seeds: &mut [Option<UiValue>]) {
        let key = |rule: &RuleCondition| {
            let rule = &rule.cascade;
            (rule.layer, rule.class, rule.tier, rule.order)
        };
        if self.conditions.is_sorted_by_key(key) {
            return;
        }
        self.conditions.sort_unstable_by_key(key);
        let mut moves = SmallVec::<[usize; 32]>::from_elem(0, self.props.len());
        let mut next = 0;
        for condition in &mut self.conditions {
            let end = next + condition.range.len();
            moves[condition.range.clone()]
                .iter_mut()
                .zip(next..end)
                .for_each(|(target, position)| *target = position);
            condition.range = next..end;
            next = end;
        }
        for index in 0..moves.len() {
            while moves[index] != index {
                let target = moves[index];
                self.props.swap(index, target);
                // Reconciliation may rematch the rules after expansion seeded their values.
                if !seeds.is_empty() {
                    seeds.swap(index, target);
                }
                moves.swap(index, target);
            }
        }
    }

    pub(super) fn applies(&self, index: usize) -> bool {
        let next = self
            .conditions
            .partition_point(|rule| rule.range.end <= index);
        self.conditions
            .get(next)
            .is_none_or(|rule| index < rule.range.start || rule.matches)
    }

    pub(super) fn provenance(
        &self,
        index: usize,
    ) -> (Option<&SmolStr>, Option<&SmolStr>, Option<CascadeTier>) {
        let next = self
            .conditions
            .partition_point(|rule| rule.range.end <= index);
        let Some(rule) = self
            .conditions
            .get(next)
            .filter(|rule| rule.range.contains(&index))
        else {
            return (None, None, None);
        };
        let cascade = &rule.cascade;
        (
            (!cascade.selector_text.is_empty()).then_some(&cascade.selector_text),
            cascade.layer_name.as_ref(),
            rule.matches.then_some(cascade.tier).flatten(),
        )
    }

    pub(super) fn keep_attached(
        &mut self,
        previous: &Self,
        tag: &str,
        state: &NodeStyleState,
        runtime: RuntimeAttrs<'_>,
    ) {
        for condition in &previous.conditions {
            if condition.cascade.class == SourceClass::Shared {
                continue;
            }
            let mut cascade = condition.cascade.clone();
            let start = self.props.len();
            self.props
                .extend(previous.props[condition.range.clone()].iter().map(
                    |Property(name, value, span)| {
                        let value = match value {
                            PropertyValue::Literal(value) => PropertyValue::Literal(value.clone()),
                            PropertyValue::Bound(binding) => PropertyValue::Bound(binding.clone()),
                            PropertyValue::Declaration(entries, effect) => {
                                PropertyValue::Declaration(entries.clone(), effect.clone())
                            }
                        };
                        Property(name.clone(), value, *span)
                    },
                ));
            cascade.tier = condition.selector.matching_tier(tag, state, runtime);
            self.conditions.push(RuleCondition {
                selector: condition.selector.clone(),
                range: start..self.props.len(),
                matches: cascade.tier.is_some(),
                cascade,
            });
        }
        self.finish(&mut []);
    }

    pub(super) fn sync(
        &mut self,
        tag: &str,
        state: &NodeStyleState,
        runtime: RuntimeAttrs<'_>,
        seeds: &mut [Option<UiValue>],
    ) -> bool {
        let mut changed = false;
        let mut tier_changed = false;
        for condition in &mut self.conditions {
            let next = condition.selector.matching_tier(tag, state, runtime);
            if let Some(tier) = next {
                tier_changed |= condition.cascade.tier.replace(tier) != Some(tier);
            }
            let matches = next.is_some();
            changed |= std::mem::replace(&mut condition.matches, matches) != matches;
        }
        if tier_changed {
            self.finish(seeds);
        }
        changed || tier_changed
    }

    pub(super) fn watches(&self, states: PseudoState) -> bool {
        self.conditions
            .iter()
            .any(|rule| rule.selector.watched_states().intersects(states))
    }

    fn watch(&self, tree: &mut UiTree, id: NodeId) {
        let states = self
            .conditions
            .iter()
            .fold(PseudoState::empty(), |states, rule| {
                states | rule.selector.watched_states()
            });
        let keys = self.conditions.iter().flat_map(|rule| {
            rule.selector
                .attributes()
                .filter_map(|(key, _)| runtime_attr(key).then_some(key.as_str()))
        });
        tree.watch_pseudo(id, states);
        tree.watch_state_attrs(id, keys);
    }
}

data_records! {
    [] pub(super) struct Rule {
        pub(super) selector: Arc<Selector>, pub(super) file: u32, pub(super) visibility: Visibility, pub(super) layer: usize,
        pub(super) selector_text: SmolStr, pub(super) layer_name: Option<SmolStr>,
        pub(super) span: SourceSpan,
        pub(super) properties: Vec<(Node, Option<Effect>)>,
        pub(super) tokens: Vec<Node>,
        class: SourceClass, order: Option<(usize, usize)>,
    }
    [Default] pub(super) struct Theme { pub(super) sheet: StyleSheet, pub(super) tokens: FxHashMap<SmolStr, Entry>, }
    [Default] pub(super) struct StyleSheet {
        pub(super) rules: Vec<Rule>, index: RuleIndex,
    }
}

impl Rule {
    fn bind_endpoints(
        &mut self,
        program: &CompiledModule,
        callee: Option<&str>,
        owner_tag: &str,
    ) -> Result<()> {
        let part_owner = |component: &str| {
            if component.is_empty() {
                return callee.map(SmolStr::new);
            }
            if let Some(handle) = component.strip_prefix('&') {
                return program.handle_template(self.file, handle);
            }
            Some(program.template_name(self.file, component))
        };
        Arc::get_mut(&mut self.selector)
            .expect("selectors are uniquely owned during compilation")
            .bind_endpoints(
                &|component, part| {
                    let owner = part_owner(component)?;
                    (callee.is_none_or(|callee| callee == owner)
                        && program.parts.contains(&owner, part))
                    .then(|| {
                        if component.starts_with('&') {
                            component.into()
                        } else {
                            owner
                        }
                    })
                },
                self.span,
            )?;
        Arc::get_mut(&mut self.selector)
            .expect("unique selector")
            .bind_facts(program, self.span, owner_tag)?;
        for (component, part) in self.selector.arms().filter_map(Selector::endpoint) {
            let owner = if component.starts_with('&') {
                part_owner(component).expect("linked endpoint")
            } else {
                component.into()
            };
            for (property, effect) in &self.properties {
                program
                    .parts
                    .validate_style(&owner, part, property, effect.as_ref())?;
            }
        }
        Ok(())
    }

    pub(super) fn targets_root(&self) -> bool {
        self.selector.arms().any(|arm| arm.endpoint().is_none())
    }

    pub(super) fn local_selector(&self) -> Arc<Selector> {
        self.selector.clone()
    }

    pub(super) fn instance_selector(
        &self,
        root: bool,
        component: &str,
        invocation_scope: usize,
        state: &NodeStyleState,
    ) -> Option<Arc<Selector>> {
        Selector::select_arms(&self.selector, |arm| {
            arm.endpoint().map_or(root, |(_, part)| {
                state
                    .endpoints
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|endpoint| {
                        endpoint.component == component
                            && endpoint.name == part
                            && endpoint.invocation_scope == invocation_scope
                    })
            })
        })
    }

    pub(super) fn visible_in(
        &self,
        program: &CompiledModule,
        file: u32,
        named_theme: bool,
    ) -> bool {
        self.arm_visible_in(program, file, named_theme, &self.selector)
    }

    pub(in crate::patch) fn arm_visible_in(
        &self,
        program: &CompiledModule,
        file: u32,
        named_theme: bool,
        arm: &Selector,
    ) -> bool {
        if arm.uses_own_handle() && self.file != file {
            return false;
        }
        if self.file == file {
            return true;
        }
        let source = &program.source;
        if self.visibility == Visibility::Private
            || self.visibility == Visibility::Package && !source.same_package(file, self.file)
        {
            return false;
        }
        source.module_scope(file).map_or_else(
            || program.visible_from(file, self.file),
            |scope| scope.sheet_visible(self.file, self.visibility),
        ) || named_theme && source.namespace(file) == source.namespace(self.file)
    }

    fn visible_at(
        &self,
        program: &CompiledModule,
        file: u32,
        named_theme: bool,
        arm: &Selector,
        state: &NodeStyleState,
    ) -> bool {
        self.arm_visible_in(program, file, named_theme, arm)
            || arm.endpoint().is_some_and(|(component, name)| {
                state
                    .endpoints
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|endpoint| {
                        endpoint.component == component
                            && endpoint.name == name
                            && self.arm_visible_in(program, endpoint.scope_file, named_theme, arm)
                    })
            })
    }
}

#[derive(Debug, Default)]
pub(super) struct AttachedStyles {
    rules: FxHashMap<SourceSpan, Rule>,
}

impl AttachedStyles {
    pub(super) fn compile(program: &CompiledModule, keyframes: &Keyframes) -> Result<Self> {
        let mut rules = FxHashMap::default();
        let mut files = FxHashMap::default();
        for declaration in &program.source.declarations {
            let order = files.len();
            files.entry(declaration.span.file_id).or_insert(order);
        }
        let mut pending: Vec<_> = program.source.declarations("template").collect();
        while let Some(owner) = pending.pop() {
            let instance = owner.tag == "use";
            let callee = instance
                .then(|| owner.name())
                .transpose()?
                .map(|name| program.template_name(owner.span.file_id, name));
            for block in owner.children.iter().filter(|child| child.tag == "style") {
                block.span.ensure(
                    instance || !super::is_flow(&owner.tag) && owner.tag != "template",
                    "attached style requires a node or component call",
                )?;
                let (mut selector, selector_text) = selector_list(block, false)?;
                if let Some(callee) = &callee {
                    selector.bind_instance_root(
                        &|name| program.template_name(block.span.file_id, name) == *callee,
                        block.span,
                    )?;
                }
                let layer_name = block
                    .prop("layer")
                    .map(|entry| entry.require_text("expected a layer name"))
                    .transpose()?;
                let layer = layer_index(layer_name.unwrap_or("components"), block.span)?;
                let properties = rule_properties(
                    &program.source,
                    block,
                    keyframes,
                    &program.custom_tags,
                    &selector,
                    if instance { "" } else { &owner.tag },
                )?;
                let mut rule = Rule {
                    selector: Arc::new(selector),
                    file: block.span.file_id,
                    visibility: Visibility::Private,
                    layer,
                    selector_text,
                    layer_name: layer_name.map(SmolStr::new),
                    span: block.span,
                    properties,
                    tokens: block
                        .children
                        .iter()
                        .filter(|node| node.tag == "tokens")
                        .cloned()
                        .collect(),
                    class: if instance {
                        SourceClass::Instance
                    } else {
                        SourceClass::Local
                    },
                    order: Some((files[&block.span.file_id], block.span.start)),
                };
                rule.bind_endpoints(
                    program,
                    callee.as_deref(),
                    if instance { "" } else { &owner.tag },
                )?;
                rules.insert(block.span, rule);
            }
            pending.extend(owner.children.iter().filter(|child| child.tag != "style"));
        }
        Ok(Self { rules })
    }

    pub(super) fn get(&self, span: SourceSpan) -> Option<&Rule> {
        self.rules.get(&span)
    }

    pub(super) fn selector_facts(&self, attrs: &mut FxHashSet<SmolStr>, rtl: &mut bool) {
        for rule in self.rules.values() {
            attrs.extend(rule.selector.attributes().map(|(name, _)| name.clone()));
            *rtl |= rule.selector.uses_rtl();
        }
    }
}

type MatchedRule<'a> = (usize, &'a Rule, Arc<Selector>);

type RuleBuckets = FxHashMap<SmolStr, Vec<usize>>;

#[derive(Debug, Default)]
struct RuleIndex {
    ids: RuleBuckets,
    classes: RuleBuckets,
    tags: RuleBuckets,
    endpoints: RuleBuckets,
    universal: Vec<usize>,
    multi_index: bool,
}

impl RuleIndex {
    fn push(
        &mut self,
        index: usize,
        rule: &Rule,
        check: impl Fn(usize) -> Checked<()>,
    ) -> Checked<()> {
        let push = |bucket: &mut Vec<usize>| -> Checked<bool> {
            if bucket.last() == Some(&index) {
                return Ok(false);
            }
            let count = bucket
                .len()
                .checked_add(1)
                .ok_or_else(|| invalid(rule.span, "cascade bucket count overflow"))?;
            check(count)?;
            bucket.push(index);
            Ok(true)
        };
        let mut inserted = false;
        for key in rule.selector.index_keys() {
            let keyed = match key {
                IndexKey::Id(name) => Some((&mut self.ids, name)),
                IndexKey::Class(name) => Some((&mut self.classes, name)),
                IndexKey::Tag(name) => Some((&mut self.tags, name)),
                IndexKey::Endpoint(name) => Some((&mut self.endpoints, name)),
                IndexKey::Universal => None,
            };
            let added = if let Some((buckets, name)) = keyed {
                if let Some(bucket) = buckets.get_mut(name) {
                    push(bucket)?
                } else {
                    check(1)?;
                    buckets.insert(name.clone(), vec![index]);
                    true
                }
            } else {
                push(&mut self.universal)?
            };
            if added {
                self.multi_index |= std::mem::replace(&mut inserted, true);
            }
        }
        Ok(())
    }

    fn visit(&self, tag: &str, node: &NodeStyleState, mut visit: impl FnMut(&[usize])) {
        let mut keyed = |bucket: Option<&Vec<usize>>| {
            if let Some(bucket) = bucket {
                visit(bucket);
            }
        };
        keyed(node.selector_id.as_ref().and_then(|key| self.ids.get(key)));
        for endpoint in node.endpoints.as_deref().unwrap_or_default() {
            keyed(self.endpoints.get(&endpoint.name));
        }
        keyed(self.tags.get(tag));
        keyed(Some(&self.universal));
        for class in &node.classes {
            keyed(self.classes.get(class));
        }
    }
}

#[derive(Clone, Copy, Default)]
struct CandidateWord {
    generation: u32,
    bits: u32,
}

#[derive(Default)]
struct CandidateScratch {
    generation: u32,
    words: Vec<CandidateWord>,
}

impl CandidateScratch {
    fn begin(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.words.fill(CandidateWord::default());
            self.generation = 1;
        }
    }

    fn insert(&mut self, index: usize) -> bool {
        let width = u32::BITS as usize;
        let word_index = index / width;
        if word_index >= self.words.len() {
            self.words.resize(word_index + 1, CandidateWord::default());
        }
        let word = &mut self.words[word_index];
        if word.generation != self.generation {
            *word = CandidateWord {
                generation: self.generation,
                bits: 0,
            };
        }
        let bit = 1 << (index % width);
        let first_visit = word.bits & bit == 0;
        word.bits |= bit;
        first_visit
    }
}

thread_local! {
    // Independent queries can share a compiled module across threads.
    static CANDIDATE_SCRATCH: RefCell<CandidateScratch> = const { RefCell::new(CandidateScratch {
        generation: 0,
        words: Vec::new(),
    }) };
}

#[cfg(test)]
#[test]
fn warmed_candidate_visits_reuse_scratch_across_nodes_and_sheets() {
    let source = r#"
@fret(1)
style (.one, .two) { opacity: 0.25 }
theme alternate {
    style (.one, .two) { opacity: 0.75 }
}
template Main { box }
"#;
    let program = crate::parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap();
    let themes = [SmolStr::new_static("alternate")];
    let mut state = NodeStyleState::default();
    state.add_classes("one two");
    let query = || {
        let matches = program.matching_style_rules("box", 0, &state, &themes);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].0, 0);
        assert_eq!(matches[1].0, 1);
    };
    query();
    let allocation = allocation_counter::measure(|| {
        for _ in 0..32 {
            query();
        }
    });
    assert_eq!(allocation.count_total, 0);
}

impl StyleSheet {
    fn push(&mut self, rule: Rule) -> Checked<()> {
        self.rules.push(rule);
        Ok(())
    }

    pub(super) fn matching<'a>(
        &'a self,
        tag: &str,
        node: &super::NodeStyleState,
        select: impl Fn(&Rule) -> Option<Arc<Selector>>,
        order_offset: usize,
        out: &mut SmallVec<[MatchedRule<'a>; 8]>,
    ) {
        let mut collect = |mut scratch: Option<&mut CandidateScratch>| {
            self.index.visit(tag, node, |bucket| {
                out.extend(bucket.iter().filter_map(|&index| {
                    if scratch
                        .as_deref_mut()
                        .is_some_and(|seen| !seen.insert(index))
                    {
                        return None;
                    }
                    let rule = &self.rules[index];
                    let selector = select(rule)?;
                    selector.potentially_matches(tag, node).then_some((
                        order_offset + index,
                        rule,
                        selector,
                    ))
                }));
            });
        };
        // Several memberships can name the same public endpoint bucket.
        if self.index.multi_index || node.endpoints.as_deref().is_some_and(|ids| ids.len() > 1) {
            let mut collect_unique = |scratch: &mut CandidateScratch| {
                scratch.begin();
                collect(Some(scratch));
            };
            if CANDIDATE_SCRATCH
                .try_with(|scratch| collect_unique(&mut scratch.borrow_mut()))
                .is_err()
            {
                collect_unique(&mut CandidateScratch::default());
            }
        } else {
            collect(None);
        }
    }

    pub(super) fn selector_attrs(&self, out: &mut FxHashSet<SmolStr>) {
        out.extend(
            self.rules
                .iter()
                .flat_map(|rule| rule.selector.attributes().map(|(name, _)| name.clone())),
        );
    }

    pub(super) fn bind_endpoints(&mut self, program: &CompiledModule) -> Checked<()> {
        let source = &program.source;
        self.rules.sort_by_key(|rule| {
            (
                source.import_dag.order(rule.file),
                rule.span.start,
                source.namespace(rule.file),
            )
        });
        for (index, rule) in self.rules.iter_mut().enumerate() {
            rule.bind_endpoints(program, None, "")?;
            self.index.push(index, rule, |count| {
                program.check_limit(SandboxLimit::RulesPerBucket, count, rule.span)
            })?;
        }
        Ok(())
    }

    pub(super) fn uses_rtl(&self) -> bool {
        self.rules.iter().any(|rule| rule.selector.uses_rtl())
    }
}

impl CompiledModule {
    pub(super) fn admission_style_rules<'a>(
        &'a self,
        node: &'a super::MountedNode,
        themes: &'a [SmolStr],
    ) -> impl Iterator<Item = &'a Rule> + 'a {
        let state = &node.style;
        let names = themes
            .iter()
            .map(SmolStr::as_str)
            .chain(state.theme.names());
        let dynamic_classes = node.props.iter().any(|Property(name, value, _)| {
            matches!(value, PropertyValue::Bound(_))
                && (matches!(name.as_str(), "class" | "@caller-class")
                    || name.starts_with("class:"))
        });
        self.base
            .sheet
            .rules
            .iter()
            .map(|rule| (false, rule))
            .chain(self.rules(names).map(|rule| (true, rule)))
            .filter_map(move |(named, rule)| {
                rule.selector
                    .arms()
                    .any(|arm| {
                        arm.admits_visual(&node.tag, state, dynamic_classes)
                            && rule.visible_at(self, node.span.file_id, named, arm, state)
                    })
                    .then_some(rule)
            })
    }

    pub(super) fn matching_style_rules(
        &self,
        tag: &str,
        file: u32,
        state: &NodeStyleState,
        themes: &[SmolStr],
    ) -> SmallVec<[MatchedRule<'_>; 8]> {
        let scoped: SmallVec<[_; 4]> = state.theme.names().collect();
        let names = themes
            .iter()
            .map(SmolStr::as_str)
            .chain(scoped.into_iter().rev());
        let sheets = std::iter::once((false, &self.base))
            .chain(names.filter_map(|name| self.themes.get(name).map(|theme| (true, theme))));
        let mut rules = SmallVec::new();
        let mut source_order = 0;
        for (named, sheet) in sheets {
            sheet.sheet.matching(
                tag,
                state,
                |rule| {
                    Selector::select_arms(&rule.selector, |arm| {
                        rule.visible_at(self, file, named, arm, state)
                    })
                },
                source_order,
                &mut rules,
            );
            source_order += sheet.sheet.rules.len();
        }
        rules.sort_unstable_by_key(|&(index, rule, _)| (rule.layer, index));
        rules
    }
}

impl Theme {
    pub(super) fn add(
        &mut self,
        source: &UiBlueprint,
        node: &Node,
        keyframes: &Keyframes,
        custom_tags: &[CustomTagSpec],
        layers: &LayerOrder,
    ) -> Result<()> {
        match node.tag.as_str() {
            "style" => self.add_rule(source, node, keyframes, custom_tags, (usize::MAX, None)),
            "layer" => {
                let name = node.name()?;
                let layer = (
                    *layers
                        .get(name)
                        .ok_or_else(|| invalid(node.span, "unknown style layer"))?,
                    Some(name),
                );
                for child in &node.children {
                    child
                        .span
                        .ensure(child.tag == "style", "layer blocks require style rules")?;
                    self.add_rule(source, child, keyframes, custom_tags, layer)?;
                }
                Ok(())
            }
            _ => self.add_token(source, node),
        }
    }

    fn add_rule<'a>(
        &mut self,
        source: &UiBlueprint,
        node: &'a Node,
        keyframes: &Keyframes,
        custom_tags: &[CustomTagSpec],
        (_, mut layer_name): (usize, Option<&'a str>),
    ) -> Result<()> {
        let mut layer = layer_index("components", node.span)?;
        let (selector, selector_text) = {
            if let Some(name) = layer_name {
                layer = layer_index(name, node.span)?;
            }
            if let Some(entry) = node.prop("layer") {
                let name = entry.require_text("expected a layer name")?;
                let explicit = layer_index(name, entry.span)?;
                entry.span.ensure(
                    layer_name.is_none_or(|parent| parent == name),
                    "conflicting style layer",
                )?;
                layer = explicit;
                layer_name = Some(name);
            }
            selector_list(node, true)?
        };
        let properties = rule_properties(
            source,
            node,
            keyframes,
            custom_tags,
            &selector,
            selector.tag(),
        )?;
        self.sheet.push(Rule {
            selector: Arc::new(selector),
            file: node.span.file_id,
            visibility: node.visibility(),
            layer,
            selector_text,
            layer_name: layer_name.map(SmolStr::new),
            span: node.span,
            properties,
            tokens: node
                .children
                .iter()
                .filter(|node| node.tag == "tokens")
                .cloned()
                .collect(),
            class: SourceClass::Shared,
            order: None,
        })?;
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

fn rule_properties(
    source: &UiBlueprint,
    node: &Node,
    keyframes: &Keyframes,
    custom_tags: &[CustomTagSpec],
    selector: &Selector,
    tag: &str,
) -> Result<Vec<(Node, Option<Effect>)>> {
    for (name, _) in selector.attributes() {
        validate_authored_name(name, node.span)?;
    }
    let custom_tag = custom_tags
        .iter()
        .copied()
        .find(|spec| spec.matches_name(tag));
    let mut properties = Vec::new();
    for node in &node.children {
        if node.tag == "tokens" {
            continue;
        }
        let names = match node.tag.as_str() {
            "padding-inline" => &["padding-start", "padding-end"][..],
            "padding-inline-start" => &["padding-start"],
            "padding-inline-end" => &["padding-end"],
            tag => &[tag],
        };
        for authored in names {
            let name = canonical_property(tag, authored);
            validate_authored_property(name, node.span, custom_tag)?;
            if name == "direction" && selector.uses_rtl() {
                return fail(node.span, "direction cannot depend on its own :rtl state");
            }
            if name == "visual-from" {
                return fail(node.span, "visual-from is an inline-only property");
            }
            let effect = Effect::style(node, source, keyframes)?;
            {
                if name == "display" && node.arg(0).and_then(Entry::as_str) == Some("contents") {
                    return fail(
                        node.span,
                        "display: contents must be authored on the grouping node",
                    );
                }
                validate_style_property(selector, node, name, effect.as_ref(), (tag, custom_tags))?;
            }
            if effect.is_none() {
                if property_kind(tag, name, custom_tags).is_none() {
                    return fail(node.span, format!("unknown style property `{}`", node.tag));
                }
                node.require_arg(0)?;
            }
            let mut property = node.clone();
            if *authored != node.tag {
                property.tag = name.into();
            }
            properties.push((property, effect));
        }
    }
    Ok(properties)
}

pub(super) type LayerOrder = FxHashMap<SmolStr, usize>;

const CASCADE_LAYERS: [&str; 4] = ["reset", "base", "components", "overrides"];

fn layer_index(name: &str, span: SourceSpan) -> Result<usize> {
    CASCADE_LAYERS
        .iter()
        .position(|layer| *layer == name)
        .ok_or_else(|| invalid(span, format!("unknown style layer `{name}`")))
}

pub(super) fn layer_order(source: &UiBlueprint) -> Result<LayerOrder> {
    let declarations = source
        .declarations
        .iter()
        .flat_map(|node| {
            if node.tag == "theme" {
                &node.children
            } else {
                std::slice::from_ref(node)
            }
        })
        .filter(|node| node.tag == "layer");
    for node in declarations {
        node.span.ensure(
            node.has_block && !node.exported && node.entries.len() == 1,
            "expected one layer block",
        )?;
        layer_index(node.name()?, node.require_arg(0)?.span)?;
    }
    Ok(CASCADE_LAYERS
        .into_iter()
        .enumerate()
        .map(|(index, name)| (name.into(), index))
        .collect())
}

fn selector_list(node: &Node, shared: bool) -> Result<(Selector, SmolStr)> {
    let mut selectors = node.args().map(|entry| -> Result<_> {
        let text = entry.require_text("expected selector text")?;
        Ok((Selector::from_fragment(text, entry.span)?, text))
    });
    let (mut selector, mut text) = match selectors.next().transpose()? {
        Some((selector, text)) => (selector, text.to_owned()),
        None if !shared => (Selector::inline(), String::new()),
        None => return fail(node.span, "expected a shared selector"),
    };
    for alternative in selectors {
        let (alternative, authored) = alternative?;
        selector.add_alternative(alternative);
        text.push_str(", ");
        text.push_str(authored);
    }
    if shared {
        selector.admit_shared_budget(node.span)?;
    }
    for predicate in node
        .entries
        .iter()
        .filter(|entry| entry.field() == "@predicates")
    {
        let source = predicate.require_text("expected a nested style predicate")?;
        selector.and_checked(Selector::from_fragment(source, predicate.span)?);
    }
    Ok((selector, text.into()))
}

fn validate_style_property(
    selector: &Selector,
    node: &Node,
    name: &str,
    effect: Option<&Effect>,
    (tag, custom_tags): (&str, &[CustomTagSpec]),
) -> Result<()> {
    let property = match effect {
        Some(Effect::Transition(..)) => canonical_property("", node.name()?),
        _ => name,
    };
    node.span.ensure(
        !selector
            .attributes()
            .any(|(attribute, _)| attribute == property)
            && !property.starts_with("data-visual-")
            && !matches!(property, "id" | "key" | "part" | "class")
            && !property.starts_with("class:")
            && !property.starts_with("bind:")
            && !node.tag.starts_with("bind:"),
        "style cannot write selector facts or identity",
    )?;
    if selector
        .attributes()
        .any(|(attribute, _)| attribute.starts_with("data-visual-"))
    {
        node.span.ensure(
            matches!(effect, None | Some(Effect::Transition(..))) && visual_property(property),
            "visual projection can only drive paint or compositing properties",
        )?;
    } else if selector
        .watched_states()
        .intersects(PseudoState::HOVERED | PseudoState::ACTIVE | PseudoState::DRAG_OVER)
    {
        node.span.ensure(
            !matches!(
                effect,
                Some(Effect::Layout(..) | Effect::Exit(..) | Effect::Animation(..))
            ) && (matches!(effect, Some(Effect::Cue(..)))
                || crate::schema::resolve_property_effects(tag, property, custom_tags).is_none_or(
                    |effects| {
                        effects.iter().all(|effect| {
                            !matches!(
                                effect,
                                crate::schema::PropertyEffect::Layout
                                    | crate::schema::PropertyEffect::Hit
                                    | crate::schema::PropertyEffect::Match
                                    | crate::schema::PropertyEffect::Identity
                                    | crate::schema::PropertyEffect::Control
                                    | crate::schema::PropertyEffect::Privacy
                            )
                        })
                    },
                )),
            "pointer-dependent style cannot drive hit geometry or layout",
        )?;
    }
    Ok(())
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

pub(super) fn rule_property<'a>(
    tag: &str,
    spec: Option<CustomTagSpec>,
    name: &'a str,
) -> (&'a str, &'a str) {
    let canonical = canonical_property(tag, name);
    let runtime = spec.map_or(canonical, |spec| spec.runtime_property(canonical));
    (canonical, runtime)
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
    node.rules.watch(tree, id);
    tree.set_exit_transition(id, node.rules.watches(PseudoState::ENDING));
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
    let mut fact_bindings = SmallVec::<[_; 0]>::new();
    for (index, Property(name, prop, _)) in node.properties() {
        let name = name.as_str();
        let seed = seeds.get_mut(index).and_then(Option::take);
        if name.starts_with("@fact:") {
            if let PropertyValue::Bound(expr) = prop {
                fact_bindings.push((name.into(), expr.clone(), seed));
            }
            continue;
        }
        if let PropertyValue::Declaration(_, effect) = prop {
            effects.apply(effect, |name| store.action_interner_mut().intern(name));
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
                cascade_edge(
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
    bindings.extend(fact_bindings);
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
