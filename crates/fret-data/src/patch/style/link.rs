//! Link-time class domains and cross-module cascade validation.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::iter::successors;
use std::sync::Arc;

use fret_core::PseudoState;
#[cfg(feature = "source")]
use fret_syntax::ast::{AstNode, Expr as SyntaxExpr};
#[cfg(feature = "source")]
use fret_syntax::{SyntaxElement, SyntaxKind as K, SyntaxNode};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::super::expand::{
    CallProperty, call_instance_child, call_properties, call_root_properties, element_declarations,
    match_arms, match_tests, projected_content, projected_slot, selector_key,
};
use super::super::parts::{Endpoint, Forward, exports};
use super::super::{CompiledModule, CustomTagSpec, NodeStyleState, Template, is_flow};
use super::selector::{AttributeValue, runtime_attr, runtime_attribute_value};
use super::{Rule, Selector, StyleSheet, Theme, rule_property, shorthand_overrides};
use crate::asset::Visibility;
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, PropExpr, SourceSpan,
    SpanCheck, fail, parameter_name, use_argument,
};
use crate::expr::{CompiledExpr as Expr, EvalScratch, ExprType, TypedPattern};
#[cfg(feature = "source")]
use crate::expr::{
    ExprOptions, LinkContext, PathAccess, PatternCase, format_segment, leaf_literal, parse_body,
    query_path,
};
use crate::lowering::types::{Members, Type, TypeId};
use crate::motion::Effect;
use crate::schema::edge_targets;
#[cfg(feature = "source")]
use crate::value::PathInterner;
use crate::value::{UiValue, ValueKind};
use UiValue::{I64, Null};

#[derive(Clone, PartialEq)]
struct Choice {
    scope: usize,
    subject: SmolStr,
    value: UiValue,
    relation: Relation,
}
type Choices = SmallVec<[Choice; 2]>;
type Domain = Vec<Alternative>;

#[derive(Clone, PartialEq)]
struct Alternative {
    value: UiValue,
    choices: Choices,
}

impl Alternative {
    fn literal(value: UiValue) -> Self {
        Self {
            value,
            choices: Choices::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relation {
    Eq,
    Ne,
    Lt,
    #[cfg(feature = "source")]
    Le,
    Gt,
    #[cfg(feature = "source")]
    Ge,
}

impl Relation {
    #[cfg(feature = "source")]
    fn negate(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Ge => Self::Lt,
        }
    }

    #[cfg(feature = "source")]
    fn reverse(self) -> Self {
        match self {
            Self::Eq | Self::Ne => self,
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Gt => Self::Lt,
            Self::Ge => Self::Le,
        }
    }

    fn accepts(self, value: &UiValue, bound: &UiValue) -> Option<bool> {
        match self {
            Self::Eq => Some(crate::expr::values_equal(value, bound)),
            Self::Ne => Some(!crate::expr::values_equal(value, bound)),
            Self::Lt => Some(value_order(value, bound)? == Ordering::Less),
            #[cfg(feature = "source")]
            Self::Le => Some(value_order(value, bound)? != Ordering::Greater),
            Self::Gt => Some(value_order(value, bound)? == Ordering::Greater),
            #[cfg(feature = "source")]
            Self::Ge => Some(value_order(value, bound)? != Ordering::Less),
        }
    }

    fn bound(self) -> Option<Ordering> {
        match self {
            Self::Lt => Some(Ordering::Less),
            Self::Gt => Some(Ordering::Greater),
            #[cfg(feature = "source")]
            Self::Le => Some(Ordering::Less),
            #[cfg(feature = "source")]
            Self::Ge => Some(Ordering::Greater),
            _ => None,
        }
    }
}

fn value_order(left: &UiValue, right: &UiValue) -> Option<Ordering> {
    match (left.as_str(), right.as_str()) {
        (Some(left), Some(right)) => Some(left.cmp(right)),
        _ => crate::expr::numeric_order(left, right),
    }
}

impl Choice {
    fn conflicts_with(&self, other: &Self) -> bool {
        if self.scope != other.scope || self.subject != other.subject {
            return false;
        }
        if self.relation == Relation::Eq {
            return other.relation.accepts(&self.value, &other.value) == Some(false);
        }
        if other.relation == Relation::Eq {
            return self.relation.accepts(&other.value, &self.value) == Some(false);
        }
        for (lower, upper) in [(self, other), (other, self)] {
            if lower.relation.bound() == Some(Ordering::Greater)
                && upper.relation.bound() == Some(Ordering::Less)
            {
                return match value_order(&lower.value, &upper.value) {
                    Some(Ordering::Greater) => true,
                    Some(Ordering::Equal) => {
                        lower.relation == Relation::Gt || upper.relation == Relation::Lt
                    }
                    _ => false,
                };
            }
        }
        false
    }
}

fn join_choices(budget: &Budget, left: &Choices, right: &Choices) -> Option<Choices> {
    let mut union = left.clone();
    for choice in right {
        if !budget.spend(1 + union.len()) || union.iter().any(|other| choice.conflicts_with(other))
        {
            return None;
        }
        if !union.contains(choice) {
            union.push(choice.clone());
        }
    }
    Some(union)
}

fn conditioned(scope: usize, name: SmolStr, values: Vec<UiValue>) -> Domain {
    if values.len() == 1 {
        return values.into_iter().map(Alternative::literal).collect();
    }
    values
        .into_iter()
        .map(|value| Alternative {
            choices: SmallVec::from_iter([Choice {
                scope,
                subject: name.clone(),
                value: value.clone(),
                relation: Relation::Eq,
            }]),
            value,
        })
        .collect()
}

#[derive(Clone, Default)]
struct StyleSite<'a> {
    frame: usize,
    locals: FxHashMap<SmolStr, Option<Domain>>,
    caller: Option<(&'a Node, &'a Self)>,
    component: Option<&'a str>,
    component_file: u32,
    handle: Option<&'a str>,
    root: bool,
    forwarded: &'a [CallProperty<'a, &'a Self>],
    classes: &'a [(&'a Entry, &'a Self)],
    parts: &'a [Forward<'a>],
    guards: Vec<Choices>,
}

struct SelectedMatch {
    arm: usize,
    choices: Choices,
    values: Vec<UiValue>,
}

impl StyleSite<'_> {
    fn has_slot(&self, name: &str) -> bool {
        let mut frame = self;
        while let Some((call, caller)) = frame.caller {
            let Some((_, owner)) = projected_slot(&call.children, name) else {
                return false;
            };
            if owner.is_none_or(|owner| !owner.flag("@slot-relay")) {
                return true;
            }
            frame = caller;
        }
        false
    }
}

struct SheetConflicts<'a> {
    named: bool,
    sheet: &'a StyleSheet,
    tags: FxHashMap<&'a str, RefCell<SlotPairs>>,
}

type SlotPairs = FxHashMap<(usize, usize), [Option<SmolStr>; 2]>;

const CLASS_WORK_LIMIT: usize = 1_000_000;
const CASCADE_WORK_LIMIT: usize = 1_000_000;
const PAIR_LIMIT: usize = 250_000;

struct Budget {
    used: Cell<usize>,
    limit: usize,
    subject: &'static str,
}

impl Budget {
    fn new(limit: usize, subject: &'static str) -> Self {
        Self {
            used: Cell::new(0),
            limit,
            subject,
        }
    }

    fn spend(&self, amount: usize) -> bool {
        let used = self.used.get().saturating_add(amount);
        self.used.set(used);
        used <= self.limit
    }

    fn check(&self, span: SourceSpan) -> Result<()> {
        if self.used.get() > self.limit {
            return fail(
                span,
                format!(
                    "{} exceeds the link-time work limit of {}",
                    self.subject, self.limit
                ),
            );
        }
        Ok(())
    }

    fn step(&self, span: SourceSpan) -> Result<()> {
        self.spend(1);
        self.check(span)
    }
}

#[derive(PartialEq)]
struct TemplateState {
    file: u32,
    locals: FxHashMap<SmolStr, Option<Domain>>,
    guards: Vec<Choices>,
}

struct CascadeLink<'a> {
    program: &'a CompiledModule,
    conflicts: Vec<SheetConflicts<'a>>,
    static_classes: bool,
    work: Budget,
    pairs: Budget,
    next_frame: Cell<usize>,
    seen: RefCell<FxHashMap<SourceSpan, Vec<TemplateState>>>,
    visited: RefCell<FxHashSet<SourceSpan>>,
}

impl CompiledModule {
    pub(in crate::patch) fn link_cascade(&self) -> Result<()> {
        CascadeLink::new(self, true).walk()?;

        let mut link = CascadeLink::new(self, false);
        link.conflicts = link.find_competing_rules()?;
        if !link.conflicts.is_empty() {
            link.walk()?;
        }
        Ok(())
    }
}

impl<'a> CascadeLink<'a> {
    fn new(program: &'a CompiledModule, static_classes: bool) -> Self {
        Self {
            program,
            static_classes,
            conflicts: Vec::new(),
            work: if static_classes {
                Budget::new(CLASS_WORK_LIMIT, "static class analysis")
            } else {
                Budget::new(CASCADE_WORK_LIMIT, "cascade co-matching")
            },
            pairs: Budget::new(PAIR_LIMIT, "cascade rule pair checking"),
            next_frame: Cell::new(1),
            seen: RefCell::default(),
            visited: RefCell::default(),
        }
    }

    fn find_competing_rules(&self) -> Result<Vec<SheetConflicts<'a>>> {
        let program = self.program;
        let mut nodes: Vec<_> = program.source.declarations("template").collect();
        let mut tags = FxHashSet::default();
        while let Some(node) = nodes.pop() {
            nodes.extend(&node.children);
            if projected_content(node) && !is_flow(&node.tag) && node.tag != "use" {
                tags.insert(node.tag.as_str());
            }
        }
        let mut tags: Vec<_> = tags.into_iter().collect();
        tags.sort_unstable();

        let mut conflicts = Vec::new();
        let sheets = std::iter::once((false, &program.base))
            .chain(program.themes.values().map(|theme| (true, theme)));
        for (named, Theme { sheet, .. }) in sheets {
            let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
            for (index, rule) in sheet.rules.iter().enumerate() {
                if rule.visibility != Visibility::Private {
                    groups
                        .entry((rule.layer, rule.file))
                        .or_default()
                        .push(index);
                }
            }
            let groups: Vec<_> = groups.into_iter().collect();
            let mut competing = Vec::new();
            for (index, ((layer, file), left)) in groups.iter().enumerate() {
                for ((_, other), right) in groups[index + 1..]
                    .iter()
                    .take_while(|((next, _), _)| next == layer)
                {
                    self.pairs.step(sheet.rules[left[0]].span)?;
                    if program.source.import_dag.incomparable(*file, *other) {
                        competing.push((left, right));
                    }
                }
            }
            if competing.is_empty() {
                continue;
            }
            let mut competing_tags = FxHashMap::default();
            // Check whether each tag needs co-matching. Compute the remaining slot
            // pairs lazily, once the selector index has found candidates on a node.
            'tags: for &tag in &tags {
                let admits_tag = |index: usize| {
                    sheet.rules[index]
                        .selector
                        .arms()
                        .any(|arm| arm.tag().is_empty() || arm.tag() == tag)
                };
                for &(left, right) in &competing {
                    let span = sheet.rules[left[0]].span;
                    self.pairs.spend(1 + left.len() + right.len());
                    self.pairs.check(span)?;
                    let right: Vec<_> = right.iter().copied().filter(|&b| admits_tag(b)).collect();
                    for a in left.iter().copied().filter(|&a| admits_tag(a)) {
                        for &b in &right {
                            let key = (a.min(b), a.max(b));
                            let slots = self.slots(sheet, key, tag)?;
                            if slots.iter().any(Option::is_some) {
                                let pairs = [(key, slots)].into_iter().collect();
                                competing_tags.insert(tag, RefCell::new(pairs));
                                continue 'tags;
                            }
                        }
                    }
                }
            }
            if !competing_tags.is_empty() {
                conflicts.push(SheetConflicts {
                    named,
                    sheet,
                    tags: competing_tags,
                });
            }
        }
        Ok(conflicts)
    }

    fn slots(
        &self,
        sheet: &StyleSheet,
        (a, b): (usize, usize),
        tag: &str,
    ) -> Result<[Option<SmolStr>; 2]> {
        let first = &sheet.rules[a];
        self.pairs.step(first.span)?;
        let spec = self.program.custom_tag(tag);
        let slots = [false, true]
            .map(|rtl| overlapping_slot(&self.pairs, first, &sheet.rules[b], (tag, spec), rtl));
        self.pairs.check(first.span)?;
        Ok(slots)
    }

    fn walk(&self) -> Result<()> {
        let program = self.program;
        let templates = program
            .source
            .declarations
            .iter()
            .enumerate()
            .filter(|(_, node)| node.tag == "template");
        for entry in [true, false] {
            for (index, template) in templates.clone() {
                if program.entry_template_spellings.contains_key(&index) != entry
                    || !entry && self.visited.borrow().contains(&template.span)
                {
                    continue;
                }
                let name = program.template_name(template.span.file_id, template.name()?);
                self.template(
                    template,
                    &name,
                    StyleSite {
                        component_file: template.span.file_id,
                        guards: vec![Choices::new()],
                        ..StyleSite::default()
                    },
                )?;
            }
        }
        Ok(())
    }

    fn template<'b>(
        &self,
        template: &'a Node,
        component: &'b str,
        mut site: StyleSite<'b>,
    ) -> Result<()> {
        self.work.step(template.span)?;
        self.visited.borrow_mut().insert(template.span);
        if site.classes.is_empty()
            && site.forwarded.is_empty()
            && site.parts.is_empty()
            && site.handle.is_none()
            && site.caller.is_none_or(|(call, _)| call.children.is_empty())
        {
            let state = TemplateState {
                file: site.component_file,
                locals: site.locals.clone(),
                guards: site.guards.clone(),
            };
            let mut seen = self.seen.borrow_mut();
            let states = seen.entry(template.span).or_default();
            self.work.spend(states.len());
            self.work.check(template.span)?;
            if states.contains(&state) {
                return Ok(());
            }
            states.push(state);
        }
        site.component = Some(component);
        site.frame = self.next_frame.get();
        self.next_frame.set(site.frame + 1);
        site.root = true;
        for declaration in &template.children {
            if !matches!(
                declaration.tag.as_str(),
                "param" | "state" | "computed" | "out"
            ) {
                continue;
            }
            let name = declaration.name()?;
            if site.locals.contains_key(name) {
                continue;
            }
            let use_default = declaration.tag == "param" && site.caller.is_some();
            let initializer = match declaration.tag.as_str() {
                "param" if use_default => {
                    declaration.arg(1).or_else(|| declaration.prop("default"))
                }
                "computed" | "out" => declaration.arg(1),
                _ => None,
            };
            let domain = initializer
                .and_then(|entry| self.values(entry, &site))
                .or_else(|| {
                    let ty = self
                        .program
                        .type_tables
                        .declaration_type(declaration.span)?;
                    self.type_values(ty)
                        .map(|values| conditioned(site.frame, name.into(), values))
                });
            site.locals.insert(name.into(), domain);
        }
        self.body(&template.children, site, false)
    }

    fn body(&self, nodes: &'a [Node], mut site: StyleSite<'_>, implicit_slot: bool) -> Result<()> {
        let mut remaining = site.guards.clone();
        for node in nodes {
            self.work.step(node.span)?;
            if node.tag == "let" {
                if let Some(entry) = node.arg(1) {
                    site.locals
                        .insert(node.name()?.into(), self.values(entry, &site));
                }
                continue;
            }
            if !projected_content(node)
                || implicit_slot && (node.slot_input() || call_instance_child(node))
            {
                continue;
            }
            let mut child = site.clone();
            if !self.static_classes {
                match node.tag.as_str() {
                    "if" | "else-if" => {
                        let initial = if node.tag == "if" {
                            &site.guards
                        } else {
                            &remaining
                        };
                        let condition = self.bool_values(node.require_arg(0)?, &site);
                        child.guards = branch_choices(&self.work, initial, &condition, true);
                        remaining = branch_choices(&self.work, initial, &condition, false);
                    }
                    "else" => child.guards.clone_from(&remaining),
                    _ => remaining.clone_from(&site.guards),
                }
                if let Some(when) = node.prop("when") {
                    child.guards = branch_choices(
                        &self.work,
                        &child.guards,
                        &self.bool_values(when, &site),
                        true,
                    );
                }
                self.work.check(node.span)?;
                if child.guards.is_empty() {
                    continue;
                }
            }
            match node.tag.as_str() {
                "use" => self.call(node, &child)?,
                "slot" => self.slot(node, &child)?,
                "match" => self.match_body(node, child)?,
                "for" => self.loop_body(node, child)?,
                tag if is_flow(tag) => self.body(&node.children, child, false)?,
                _ => {
                    self.element(node, &child)?;
                    child.root = false;
                    child.classes = &[];
                    self.body(&node.children, child, false)?;
                }
            }
        }
        self.work
            .check(nodes.last().map_or(SourceSpan::default(), |node| node.span))
    }

    fn match_body(&self, node: &'a Node, site: StyleSite<'_>) -> Result<()> {
        let arms: Vec<_> = match_arms(node)
            .filter_map(|arm| Some((arm, self.program.type_tables.pattern(arm.span)?)))
            .collect();
        let patterns: Vec<_> = arms.iter().map(|&(_, pattern)| pattern).collect();
        let domains = match_tests(node).zip(0..).map(|(test, _column)| {
            if self.static_classes {
                return None;
            }
            let values = self.values(test, &site);
            #[cfg(feature = "source")]
            let values = values.or_else(|| {
                if self.program.portable_expressions {
                    return None;
                }
                let PropExpr::Expression(text) = &test.value else {
                    return None;
                };
                let (expr, _) = parse_body(text, false).ok()?;
                self.open_match_values(&expr, test.span, &site, &patterns, _column)
            });
            values
        });
        for selected in self.match_domains(&patterns, domains) {
            self.work.check(node.span)?;
            let (arm, pattern) = arms[selected.arm];
            let mut child = site.clone();
            child.guards = joined_guards(&self.work, &site.guards, &selected.choices);
            if child.guards.is_empty() {
                continue;
            }
            self.match_locals(&mut child, pattern, selected.values);
            self.body(&arm.children, child, false)?;
        }
        self.work.check(node.span)
    }

    fn match_locals(&self, site: &mut StyleSite<'_>, pattern: &TypedPattern, values: Vec<UiValue>) {
        let mut values = values.into_iter();
        for binding in pattern.bindings() {
            let domain = values
                .next()
                .map(|value| vec![Alternative::literal(value)])
                .or_else(|| {
                    self.type_values(binding.id?)
                        .map(|values| conditioned(site.frame, binding.name.clone(), values))
                });
            site.locals.insert(binding.name.clone(), domain);
        }
    }

    fn match_domains(
        &self,
        patterns: &[&TypedPattern],
        domains: impl Iterator<Item = Option<Domain>>,
    ) -> Vec<SelectedMatch> {
        let Some(domains) = domains.collect::<Option<Vec<_>>>() else {
            return (0..patterns.len())
                .map(|arm| SelectedMatch {
                    arm,
                    choices: Choices::new(),
                    values: Vec::new(),
                })
                .collect();
        };
        let mut snapshots = vec![(Choices::new(), SmallVec::<[UiValue; 8]>::new(), false)];
        for domain in domains {
            let mut next = Vec::new();
            for (choices, values, open) in snapshots {
                for alternative in &domain {
                    if !self.work.spend(1) {
                        return Vec::new();
                    }
                    if let Some(choices) = join_choices(&self.work, &choices, &alternative.choices)
                    {
                        let open = open
                            || alternative
                                .choices
                                .iter()
                                .any(|choice| choice.relation == Relation::Ne);
                        let mut values = values.clone();
                        values.push(alternative.value.clone());
                        next.push((choices, values, open));
                    }
                }
            }
            snapshots = next;
        }
        snapshots
            .into_iter()
            .filter_map(|(choices, values, open)| {
                patterns.iter().enumerate().find_map(|(arm, pattern)| {
                    if !self.work.spend(1 + pattern.comparison_count()) {
                        return None;
                    }
                    let selection = pattern.select_product(&values)?;
                    Some(SelectedMatch {
                        arm,
                        choices: choices.clone(),
                        values: if open {
                            Vec::new()
                        } else {
                            selection.values.into_iter().cloned().collect()
                        },
                    })
                })
            })
            .collect()
    }

    #[cfg(feature = "source")]
    fn open_match_values(
        &self,
        test: &SyntaxNode,
        span: SourceSpan,
        scope: &StyleSite<'_>,
        patterns: &[&TypedPattern],
        column: usize,
    ) -> Option<Domain> {
        let ty = self.program.type_tables.expression_type(span, test)?;
        if !matches!(
            ty.kind,
            ValueKind::Str | ValueKind::I64 | ValueKind::U64 | ValueKind::F64
        ) {
            return None;
        }
        let mut values = Vec::new();
        for pattern in patterns.iter().flat_map(|pattern| pattern.alternatives()) {
            match pattern.columns().get(column)? {
                PatternCase::Scalar(value) if !values.contains(value) => values.push(value.clone()),
                PatternCase::Scalar(_) | PatternCase::Wildcard => {}
                _ => return None,
            }
        }
        if ty.nullable && !values.contains(&Null) {
            values.push(Null);
        }
        let subject = compact_expression(test);
        let (frame, subject) = self.subject(span.file_id, &subject, scope);
        let mut domain = conditioned(frame, subject.clone(), values.clone());
        // A lone literal still constrains the scrutinee when an open remainder exists.
        if let [item] = domain.as_mut_slice() {
            item.choices.push(Choice {
                scope: frame,
                subject: subject.clone(),
                value: item.value.clone(),
                relation: Relation::Eq,
            });
        }
        let old_len = values.len();
        add_other_value(&mut values, ty.kind);
        if values.len() > old_len {
            let value = values.pop()?;
            domain.push(Alternative {
                value,
                choices: values
                    .into_iter()
                    .map(|value| Choice {
                        scope: frame,
                        subject: subject.clone(),
                        value,
                        relation: Relation::Ne,
                    })
                    .collect(),
            });
        }
        Some(domain)
    }

    fn loop_body(&self, node: &'a Node, mut site: StyleSite<'_>) -> Result<()> {
        let (input, item, _) = node.loop_inputs()?;
        let index = node.text("@index").filter(|name| *name != "_");
        let domain = self.values(input, &site);
        self.work.check(input.span)?;
        let Some(domain) = domain.filter(|domain| {
            !self.static_classes
                || domain
                    .iter()
                    .any(|item| item.value.as_list().is_some_and(|rows| !rows.is_empty()))
        }) else {
            site.locals.insert(item.into(), None);
            if let Some(index) = index {
                site.locals.insert(index.into(), None);
            }
            return self.body(&node.children, site, false);
        };
        for alternative in domain {
            let UiValue::List(rows) = alternative.value else {
                continue;
            };
            let guards = joined_guards(&self.work, &site.guards, &alternative.choices);
            if guards.is_empty() {
                continue;
            }
            for (ordinal, value) in rows.iter().enumerate() {
                self.work.step(node.span)?;
                let mut child = site.clone();
                child.guards.clone_from(&guards);
                child
                    .locals
                    .insert(item.into(), Some(vec![Alternative::literal(value.clone())]));
                if let Some(index) = index {
                    child.locals.insert(
                        index.into(),
                        Some(vec![Alternative::literal(I64(ordinal as i64))]),
                    );
                }
                self.body(&node.children, child, false)?;
            }
        }
        Ok(())
    }

    fn call(&self, call: &'a Node, caller: &StyleSite<'_>) -> Result<()> {
        let name = self.program.template_name(call.span.file_id, call.name()?);
        let Some(index) = self.program.templates.get(&name).and_then(Template::index) else {
            return Ok(());
        };
        let template = &self.program.source.declarations[index];
        let parameters: FxHashSet<_> = template
            .children
            .iter()
            .filter(|node| node.tag == "param")
            .map(Node::name)
            .collect::<Result<_>>()?;
        let rest = template.prop("@props-pack").is_some();
        let mut classes = Vec::new();
        let mut forwarded = Vec::new();
        let mut locals = FxHashMap::default();
        for (field, entry, scope) in call_properties(call, caller, caller.forwarded, None) {
            let parameter = parameter_name(field);
            if field == "class" {
                if self.static_classes {
                    self.finite_class(entry, scope)?;
                }
                classes.push((entry, scope));
            }
            if parameters.contains(parameter)
                || !rest && parameters.is_empty() && use_argument(entry).is_some()
            {
                locals.insert(parameter.into(), self.values(entry, scope));
            } else if rest && field != "class" {
                forwarded.push((field, entry, scope));
            }
        }
        classes.extend_from_slice(caller.classes);
        forwarded.extend(call_root_properties(call, caller));
        if caller.root {
            forwarded.extend(
                caller
                    .forwarded
                    .iter()
                    .copied()
                    .filter(|(_, entry, _)| crate::blueprint::call_root_property(entry)),
            );
        }
        let parts: Vec<_> = exports(call)
            .flat_map(|(public, target, _)| {
                site_endpoints(caller, public)
                    .into_iter()
                    .map(move |endpoint| Forward { target, endpoint })
            })
            .collect();
        self.template(
            template,
            &name,
            StyleSite {
                caller: Some((call, caller)),
                component_file: call.span.file_id,
                handle: call.text("@handle"),
                locals,
                classes: &classes,
                forwarded: &forwarded,
                parts: &parts,
                guards: caller.guards.clone(),
                ..StyleSite::default()
            },
        )
    }

    fn slot(&self, slot: &'a Node, site: &StyleSite<'_>) -> Result<()> {
        let name = slot.name()?;
        let mut frame = site;
        while let Some((call, caller)) = frame.caller {
            let Some((nodes, owner)) = projected_slot(&call.children, name) else {
                break;
            };
            if owner.is_some_and(|owner| owner.flag("@slot-relay")) {
                frame = caller;
                continue;
            }
            let mut projected = caller.clone();
            projected.root = site.root;
            projected.classes = site.classes;
            projected.forwarded = site.forwarded;
            projected.guards.clone_from(&site.guards);
            for entry in slot
                .entries
                .iter()
                .filter(|entry| use_argument(entry).is_some())
            {
                let name = super::super::expand::slot_alias(owner, parameter_name(entry.field()));
                projected
                    .locals
                    .insert(name.into(), self.values(entry, site));
            }
            self.body(nodes, projected, owner.is_none())?;
            if !self.static_classes {
                return Ok(());
            }
            break;
        }
        self.body(&slot.children, site.clone(), false)
    }

    fn element(&self, node: &Node, scope: &StyleSite<'_>) -> Result<()> {
        if !self.static_classes
            && !self
                .conflicts
                .iter()
                .any(|conflict| conflict.tags.contains_key(node.tag.as_str()))
        {
            return Ok(());
        }
        let properties =
            element_declarations(node, scope, scope.forwarded, scope.classes, scope.root);
        let mut class_inputs = Vec::new();
        let mut conditional_classes = SmallVec::<[_; 4]>::new();
        for (name, _, entry, declaring_scope) in &properties {
            if matches!(*name, "class" | "@caller-class") {
                if self.static_classes {
                    self.finite_class(entry, declaring_scope)?;
                } else {
                    let domain = self
                        .values(entry, declaring_scope)
                        .map_or_else(|| self.static_values(entry, declaring_scope), Some);
                    self.work.check(entry.span)?;
                    if let Some(domain) = domain {
                        class_inputs.push((*name, domain));
                    }
                }
            } else if !self.static_classes && name.starts_with("class:") {
                conditional_classes.push((*name, *entry, *declaring_scope));
            }
        }
        if self.static_classes {
            return Ok(());
        }
        let mut state = NodeStyleState {
            selector_id: selector_key(node, &properties).map(Into::into),
            ..NodeStyleState::default()
        };
        let endpoints: Vec<_> = exports(node)
            .flat_map(|(public, _, _)| site_endpoints(scope, public))
            .collect();
        if !endpoints.is_empty() {
            state.endpoints = Some(endpoints.into());
        }
        for (name, domain) in &class_inputs {
            for value in domain {
                add_link_classes(&mut state, name, &value.value);
            }
        }
        for (name, _, _) in &conditional_classes {
            state.add_classes(&name[6..]);
        }
        let program = self.program;
        let mut exact = NodeStyleState {
            selector_id: state.selector_id.clone(),
            endpoints: state.endpoints.clone(),
            ..NodeStyleState::default()
        };
        for SheetConflicts { named, sheet, tags } in &self.conflicts {
            let Some(pairs) = tags.get(node.tag.as_str()) else {
                continue;
            };
            let mut candidates = SmallVec::<[usize; 16]>::new();
            sheet.index.visit(&node.tag, &state, |bucket| {
                candidates.extend_from_slice(bucket)
            });
            candidates.sort_unstable();
            candidates.dedup();
            let candidates: SmallVec<[_; 16]> = candidates
                .into_iter()
                .filter_map(|index| {
                    let rule = &sheet.rules[index];
                    if rule.visibility == Visibility::Private {
                        return None;
                    }
                    let selector = Selector::select_arms(&rule.selector, |arm| {
                        arm.admits_visual(&node.tag, &state, false)
                            && rule.visible_at(program, node.span.file_id, *named, arm, &state)
                    })?;
                    Some((index, selector))
                })
                .collect();
            for (index, (a, left)) in candidates.iter().enumerate() {
                for (b, right) in &candidates[index + 1..] {
                    self.pairs.step(node.span)?;
                    let first = &sheet.rules[*a];
                    let second = &sheet.rules[*b];
                    if first.layer != second.layer
                        || !program
                            .source
                            .import_dag
                            .incomparable(first.file, second.file)
                    {
                        continue;
                    }
                    let slots = {
                        use std::collections::hash_map::Entry;
                        match pairs.borrow_mut().entry((*a, *b)) {
                            Entry::Occupied(cached) => cached.get().clone(),
                            Entry::Vacant(cache) => cache
                                .insert(self.slots(sheet, (*a, *b), &node.tag)?)
                                .clone(),
                        }
                    };
                    if slots.iter().all(Option::is_none) {
                        continue;
                    }
                    let selectors = [left.as_ref(), right.as_ref()];
                    let mut fields: Vec<_> = class_inputs
                        .iter()
                        .map(|(name, domain)| (SiteField::Class(name), domain.clone()))
                        .collect();
                    for &(name, entry, scope) in &conditional_classes {
                        if selectors
                            .iter()
                            .any(|selector| selector.uses_class(&name[6..]))
                        {
                            fields.push((SiteField::Class(name), self.bool_values(entry, scope)));
                        }
                    }
                    fields.extend(properties.iter().filter_map(
                        |&(name, _, entry, declaring_scope)| {
                            self.selector_field(name, entry, declaring_scope, selectors)
                        },
                    ));
                    let runtime = runtime_attributes(selectors);
                    for (rtl, slot) in [false, true].into_iter().zip(slots) {
                        let Some(slot) = slot else { continue };
                        exact.rtl = rtl;
                        let matched = scope.guards.iter().any(|choices| {
                            CoMatch {
                                tag: &node.tag,
                                selectors,
                                budget: &self.work,
                            }
                            .fields(&exact, &fields, choices, &runtime)
                        });
                        self.work.check(node.span)?;
                        if matched {
                            let [first, second] = [a, b].map(|&index| {
                                let rule = &sheet.rules[index];
                                let uri = program
                                    .source
                                    .dependencies
                                    .get(rule.file as usize)
                                    .map_or("<source>", |dep| dep.uri.as_str());
                                format!(
                                    "`{}` ({uri}, byte {})",
                                    rule.selector_text, rule.span.start
                                )
                            });
                            let direction = if rtl { "RTL" } else { "LTR" };
                            return fail(
                                node.span,
                                format!(
                                    "cascade ambiguity on `{}`: {first} and {second} can both write `{slot}` in {direction} at the same layer and specificity",
                                    node.tag,
                                ),
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn selector_field<'b>(
        &self,
        name: &'b str,
        entry: &Entry,
        scope: &StyleSite<'_>,
        selectors: [&Selector; 2],
    ) -> Option<(SiteField<'b>, Domain)> {
        let (field, fact) = if let Some(name) = name.strip_prefix("@fact:") {
            let (id, ty) = self.program.type_tables.fact(entry.span.file_id, name)?;
            if !selectors.iter().any(|selector| selector.uses_fact(id)) {
                return None;
            }
            (SiteField::Fact(id), Some((id, ty)))
        } else if selectors
            .iter()
            .any(|selector| selector.attributes().any(|(attr, _)| attr == name))
        {
            (SiteField::Attribute(name), None)
        } else {
            return None;
        };
        let domain = self
            .values(entry, scope)
            .or_else(|| fact.and_then(|(id, ty)| self.fact_values(scope, entry, id, ty, selectors)))
            .unwrap_or_else(|| {
                let ty = self
                    .entry_type(entry)
                    .and_then(|ty| self.program.type_tables.expr_type(ty));
                let (frame, subject) =
                    self.subject(entry.span.file_id, &expression_identity(entry), scope);
                attribute_values(frame, subject, name, ty, selectors)
            });
        Some((field, domain))
    }

    fn values(&self, entry: &Entry, scope: &StyleSite<'_>) -> Option<Domain> {
        if self.static_classes {
            return self.static_values(entry, scope);
        }
        if self
            .program
            .expression(entry)
            .is_none_or(|expr| expr.self_metrics() == 0)
            && let Some(value) = super::super::validation::constant(self.program, entry)
        {
            return Some(vec![Alternative::literal(value)]);
        }
        #[cfg(feature = "source")]
        if !self.program.portable_expressions
            && let PropExpr::Expression(text) = &entry.value
        {
            let (body, prefix) =
                parse_body(text, entry.annotation.as_deref() == Some("@pure-block")).ok()?;
            return self.syntax_values(&body, (entry.span, prefix), scope);
        }
        None
    }

    fn finite_class(&self, entry: &Entry, scope: &StyleSite<'_>) -> Result<()> {
        let domain = self.static_values(entry, scope);
        self.work.check(entry.span)?;
        entry.span.ensure(
            domain.is_some_and(|values| values.iter().all(|value| value.value.as_str().is_some())),
            "`class:` requires a finite set of string literals at link time\nhelp: project a typed `@style-facts` value and match `[fact=Variant]`, or use `@class(name, cond)` for conditional membership",
        )
    }

    fn static_values(&self, entry: &Entry, scope: &StyleSite<'_>) -> Option<Domain> {
        let values = if let Some(value) = entry.literal() {
            vec![value]
        } else {
            let expr = self.program.expression(entry)?;
            let read = |path| {
                let name = self.program.symbols.resolve(path)?;
                self.static_path_values(entry.span.file_id, name, scope)
            };
            expr.finite_values(read, |amount| self.work.spend(amount))
                .or_else(|| self.type_values(self.entry_type(entry)?))?
        };
        Some(values.into_iter().map(Alternative::literal).collect())
    }

    fn static_path_values(
        &self,
        file: u32,
        name: &str,
        scope: &StyleSite<'_>,
    ) -> Option<Vec<UiValue>> {
        if let Some(slot) = name.strip_prefix("@slot:") {
            return Some(vec![UiValue::Bool(scope.has_slot(slot))]);
        }
        let (head, fields) = name.split_once('.').unwrap_or((name, ""));
        if let Some(local) = scope.locals.get(head) {
            return Some(
                local
                    .as_ref()?
                    .iter()
                    .map(|alternative| {
                        if fields.is_empty() {
                            alternative.value.clone()
                        } else {
                            Expr::literal(alternative.value.clone())
                                .project(fields)
                                .evaluate(&[], None, &mut EvalScratch::default(), None)
                        }
                    })
                    .collect(),
            );
        }
        let linked = self
            .program
            .externs
            .get(name)
            .and_then(|(contract, _)| contract.linked.as_ref())
            .or_else(|| {
                let local = self
                    .program
                    .source
                    .local_name(file, name, |key| self.program.local.contains(key))?;
                self.program
                    .definitions
                    .iter()
                    .find(|definition| definition.name == local.as_ref())?
                    .linked
                    .as_ref()
            })?;
        self.type_values(linked.id)
    }

    fn entry_type(&self, _entry: &Entry) -> Option<TypeId> {
        #[cfg(feature = "source")]
        if !self.program.portable_expressions
            && let PropExpr::Expression(text) = &_entry.value
        {
            let (expression, _) =
                parse_body(text, _entry.annotation.as_deref() == Some("@pure-block")).ok()?;
            return self
                .program
                .type_tables
                .expression_type_id(_entry.span, &expression);
        }
        None
    }

    #[cfg(feature = "source")]
    fn syntax_values(
        &self,
        expression: &SyntaxNode,
        origin: (SourceSpan, u32),
        scope: &StyleSite<'_>,
    ) -> Option<Domain> {
        if !self.work.spend(1) {
            return None;
        }
        if let Some(value) = leaf_literal(expression).ok()? {
            return Some(vec![Alternative::literal(value)]);
        }
        let mut operands = expression.children();
        match expression.kind() {
            K::ParenExpr => self.syntax_values(&operands.next()?, origin, scope),
            K::TernaryExpr => {
                let condition = self.condition(&operands.next()?, origin, scope);
                let yes = operands.next()?;
                let no = operands.next()?;
                let mut result = Vec::new();
                for (branch, expected) in [(yes, true), (no, false)] {
                    let decisions =
                        branch_choices(&self.work, &[Choices::new()], &condition, expected);
                    if decisions.is_empty() {
                        continue;
                    }
                    for value in self.syntax_values(&branch, origin, scope)? {
                        for decision in &decisions {
                            if !self.work.spend(1) {
                                return None;
                            }
                            if let Some(choices) =
                                join_choices(&self.work, decision, &value.choices)
                            {
                                push_distinct(
                                    &self.work,
                                    &mut result,
                                    Alternative {
                                        value: value.value.clone(),
                                        choices,
                                    },
                                )?;
                            }
                        }
                    }
                }
                Some(result)
            }
            K::BinaryExpr if direct_token(expression, K::Coalesce) => {
                let primary = self.syntax_values(&operands.next()?, origin, scope)?;
                let fallback = operands.next()?;
                let mut values = Vec::new();
                let fallback = if primary.iter().any(|value| value.value == Null) {
                    self.syntax_values(&fallback, origin, scope)?
                } else {
                    Vec::new()
                };
                for value in primary {
                    if value.value == Null {
                        for other in &fallback {
                            if !self.work.spend(1) {
                                return None;
                            }
                            if let Some(choices) =
                                join_choices(&self.work, &value.choices, &other.choices)
                            {
                                push_distinct(
                                    &self.work,
                                    &mut values,
                                    Alternative {
                                        value: other.value.clone(),
                                        choices,
                                    },
                                )?;
                            }
                        }
                    } else {
                        push_distinct(&self.work, &mut values, value)?;
                    }
                }
                Some(values)
            }
            K::FmtString => {
                let mut values = vec![Alternative::literal("".into())];
                for part in expression.children_with_tokens() {
                    let segments = match part {
                        SyntaxElement::Node(interpolation)
                            if interpolation.kind() == K::Interpolation =>
                        {
                            let fragment = interpolation.children().next()?;
                            let precision = interpolation
                                .children_with_tokens()
                                .find(|token| token.kind() == K::FmtPrecision)
                                .and_then(|token| {
                                    token.text().strip_prefix('.')?.parse::<usize>().ok()
                                });
                            self.syntax_values(&fragment, origin, scope)?
                                .into_iter()
                                .map(|mut value| {
                                    value.value = format_segment(&value.value, precision)?.into();
                                    Some(value)
                                })
                                .collect::<Option<_>>()?
                        }
                        SyntaxElement::Token(token) => {
                            let text = match (token.kind(), token.text()) {
                                (K::FmtText, text) => text.to_owned(),
                                (K::FmtEscape, "{{") => "{".into(),
                                (K::FmtEscape, "}}") => "}".into(),
                                (K::FmtEscape, escape) => {
                                    fret_syntax::decode_cooked_string_body(escape)?
                                }
                                _ => continue,
                            };
                            vec![Alternative::literal(text.into())]
                        }
                        _ => return None,
                    };
                    values = combine_values(&self.work, &values, &segments, |left, right| {
                        format!(
                            "{}{}",
                            left.as_str().unwrap_or_default(),
                            right.as_str().unwrap_or_default()
                        )
                        .into()
                    });
                }
                Some(values)
            }
            K::MatchExpr => {
                let arms: Vec<_> = expression
                    .children()
                    .filter(|child| child.kind() == K::ValueArm)
                    .collect();
                let patterns = arms
                    .iter()
                    .map(|arm| self.program.type_tables.value_pattern(origin.0, arm))
                    .collect::<Option<Vec<_>>>()?;
                let domains = expression
                    .children()
                    .filter(|child| SyntaxExpr::cast(child.clone()).is_some())
                    .enumerate()
                    .map(|(column, test)| {
                        self.syntax_values(&test, origin, scope).or_else(|| {
                            self.open_match_values(&test, origin.0, scope, &patterns, column)
                        })
                    });
                let mut result = Vec::new();
                for selected in self.match_domains(&patterns, domains) {
                    let arm = &arms[selected.arm];
                    let body = arm
                        .children()
                        .find(|child| SyntaxExpr::cast(child.clone()).is_some())?;
                    let mut inner = scope.clone();
                    self.match_locals(&mut inner, patterns[selected.arm], selected.values);
                    for mut value in self.syntax_values(&body, origin, &inner)? {
                        if let Some(choices) =
                            join_choices(&self.work, &selected.choices, &value.choices)
                        {
                            value.choices = choices;
                            push_distinct(&self.work, &mut result, value)?;
                        }
                    }
                }
                Some(result)
            }
            _ if self
                .program
                .type_tables
                .expression_type(origin.0, expression)
                .is_some_and(|ty| ty.kind == ValueKind::Bool && !ty.nullable) =>
            {
                Some(self.condition(expression, origin, scope))
            }
            _ => self.evaluate_finite(expression, origin, scope).or_else(|| {
                let ty = self
                    .program
                    .type_tables
                    .expression_type_id(origin.0, expression)?;
                let values = self.type_values(ty)?;
                let (frame, name) =
                    self.subject(origin.0.file_id, &compact_expression(expression), scope);
                Some(conditioned(frame, name, values))
            }),
        }
    }

    fn bool_values(&self, entry: &Entry, scope: &StyleSite<'_>) -> Domain {
        #[cfg(feature = "source")]
        if !self.program.portable_expressions
            && let PropExpr::Expression(text) = &entry.value
            && let Ok((expression, prefix)) = parse_body(text, false)
        {
            return self.condition(&expression, (entry.span, prefix), scope);
        }
        self.values(entry, scope).unwrap_or_else(|| {
            conditioned(
                scope.frame,
                format_smolstr!("{:?}", entry.value),
                bool_domain(),
            )
        })
    }

    #[cfg(feature = "source")]
    fn condition(
        &self,
        expression: &SyntaxNode,
        origin: (SourceSpan, u32),
        scope: &StyleSite<'_>,
    ) -> Domain {
        if !self.work.spend(1) {
            return Vec::new();
        }
        if expression.kind() == K::ParenExpr
            && let Some(inner) = expression.children().next()
        {
            return self.condition(&inner, origin, scope);
        }
        if expression.kind() == K::PrefixExpr
            && direct_token(expression, K::Bang)
            && let Some(inner) = expression.children().next()
        {
            return self
                .condition(&inner, origin, scope)
                .into_iter()
                .map(|mut item| {
                    item.value = UiValue::Bool(item.value != UiValue::Bool(true));
                    item
                })
                .collect();
        }
        if expression.kind() == K::BinaryExpr {
            let operands: Vec<_> = expression.children().collect();
            if let [left, right] = operands.as_slice() {
                let and = direct_token(expression, K::And);
                if and || direct_token(expression, K::Or) {
                    let left = self.condition(left, origin, scope);
                    let (active, mut result): (Domain, Domain) = left
                        .into_iter()
                        .partition(|item| item.value == UiValue::Bool(and));
                    if !active.is_empty() {
                        for item in combine_values(
                            &self.work,
                            &active,
                            &self.condition(right, origin, scope),
                            |_, value| value.clone(),
                        ) {
                            if push_distinct(&self.work, &mut result, item).is_none() {
                                return Vec::new();
                            }
                        }
                    }
                    return result;
                }
            }
        }
        if let Some(values) = self.evaluate_finite(expression, origin, scope) {
            return values;
        }
        if let Some(values) = self.comparison(expression, origin, scope) {
            return values;
        }
        let (frame, subject) =
            self.subject(origin.0.file_id, &compact_expression(expression), scope);
        conditioned(frame, subject, bool_domain())
    }

    #[cfg(feature = "source")]
    fn comparison(
        &self,
        expression: &SyntaxNode,
        origin: (SourceSpan, u32),
        scope: &StyleSite<'_>,
    ) -> Option<Domain> {
        let relation = [
            (K::EqEq, Relation::Eq),
            (K::NotEq, Relation::Ne),
            (K::Lt, Relation::Lt),
            (K::Le, Relation::Le),
            (K::Gt, Relation::Gt),
            (K::Ge, Relation::Ge),
        ]
        .into_iter()
        .find_map(|(kind, relation)| direct_token(expression, kind).then_some(relation))?;
        let mut operands = expression.children();
        let left = operands.next()?;
        let right = operands.next()?;
        for (subject, constant, relation) in [
            (&left, &right, relation),
            (&right, &left, relation.reverse()),
        ] {
            let literal = leaf_literal(constant).ok().flatten().or_else(|| {
                let values = self.evaluate_finite(constant, origin, scope)?;
                let [value] = values.as_slice() else {
                    return None;
                };
                value.choices.is_empty().then(|| value.value.clone())
            });
            let Some(value) = literal else {
                continue;
            };
            if !matches!(relation, Relation::Eq | Relation::Ne)
                && self
                    .program
                    .type_tables
                    .expression_type(origin.0, subject)
                    .is_none_or(|ty| ty.nullable)
            {
                continue;
            }
            let name = compact_expression(subject);
            let (frame, name) = self.subject(origin.0.file_id, &name, scope);
            return Some(
                [false, true]
                    .into_iter()
                    .map(|matches| Alternative {
                        value: UiValue::Bool(matches),
                        choices: SmallVec::from_iter([Choice {
                            scope: frame,
                            subject: name.clone(),
                            value: value.clone(),
                            relation: if matches { relation } else { relation.negate() },
                        }]),
                    })
                    .collect(),
            );
        }
        let normalize = |node: &SyntaxNode| {
            let name = compact_expression(node);
            self.subject(origin.0.file_id, &name, scope)
        };
        let mut terms = [normalize(&left), normalize(&right)];
        let mut relation = relation;
        if terms[0] > terms[1] {
            terms.swap(0, 1);
            relation = relation.reverse();
        }
        let [(left_frame, left), (right_frame, right)] = terms;
        let (op, invert) = match relation {
            Relation::Eq => ("==", false),
            Relation::Ne => ("==", true),
            Relation::Lt => ("<", false),
            Relation::Ge => ("<", true),
            Relation::Gt => (">", false),
            Relation::Le => (">", true),
        };
        if !matches!(relation, Relation::Eq | Relation::Ne)
            && expression.children().any(|side| {
                self.program
                    .type_tables
                    .expression_type(origin.0, &side)
                    .is_none_or(|ty| ty.nullable)
            })
        {
            return None;
        }
        Some(
            conditioned(
                0,
                format_smolstr!("{left_frame}:{left} {op} {right_frame}:{right}"),
                bool_domain(),
            )
            .into_iter()
            .map(|mut item| {
                item.value = UiValue::Bool(invert != (item.value == UiValue::Bool(true)));
                item
            })
            .collect(),
        )
    }

    fn subject(&self, file: u32, name: &str, scope: &StyleSite<'_>) -> (usize, SmolStr) {
        let (head, tail) = name.split_once('.').unwrap_or((name, ""));
        if !scope.locals.contains_key(head) {
            let program = self.program;
            if program.externs.contains_key(name) {
                return (0, name.into());
            }
            if let Some(path) = program.extern_aliases.get(&(file, head.into())) {
                return (
                    0,
                    if tail.is_empty() {
                        path.clone()
                    } else {
                        format_smolstr!("{path}.{tail}")
                    },
                );
            }
            if program.externs.contains_key(head) || name.starts_with('$') {
                return (0, name.into());
            }
            if let Some(path) = program
                .source
                .local_name(file, name, |key| program.local.contains(key))
            {
                return (0, path.into());
            }
        }
        (scope.frame, name.into())
    }

    #[cfg(feature = "source")]
    fn evaluate_finite(
        &self,
        expression: &SyntaxNode,
        (span, prefix): (SourceSpan, u32),
        scope: &StyleSite<'_>,
    ) -> Option<Domain> {
        let graph = &self.program.type_tables;
        let mut types = FxHashMap::default();
        let mut pending = vec![expression.clone()];
        while let Some(node) = pending.pop() {
            if !self.work.spend(1) {
                return None;
            }
            if matches!(node.kind(), K::NameExpr | K::Query | K::PostfixField)
                && let Some(ty) = graph.expression_type_id(span, &node)
            {
                let name = if node.kind() == K::Query {
                    query_path(&node).ok()??
                } else {
                    compact_expression(&node)
                };
                types.insert(name, ty);
            }
            pending.extend(node.children());
        }
        let mut symbols = PathInterner::default();
        let locals: Vec<_> = scope.locals.keys().map(SmolStr::as_str).collect();
        let code = Expr::compile_linked(
            expression,
            prefix,
            LinkContext {
                graph,
                span,
                pure: false,
                locals: &locals,
            },
            |name| Ok(PathAccess::whole(symbols.intern(name))),
            |name| graph.expr_type(*types.get(name)?),
            ExprOptions::default(),
            Vec::new(),
        )
        .ok()?;
        if code.self_metrics() != 0 {
            return None;
        }
        let mut inputs = Vec::new();
        for path in code.dependencies() {
            let name = symbols.resolve(path)?;
            let known = if let Some(slot) = name.strip_prefix("@slot:") {
                Some(vec![Alternative::literal(UiValue::Bool(
                    scope.has_slot(slot),
                ))])
            } else if let Some(domain) = scope.locals.get(name) {
                domain.clone()
            } else {
                None
            };
            let values = match known {
                Some(values) => values,
                None => {
                    let (frame, subject) = self.subject(span.file_id, name, scope);
                    conditioned(frame, subject, self.type_values(*types.get(name)?)?)
                }
            };
            inputs.push((path, values));
        }
        let mut assignments = vec![(Choices::new(), Vec::new())];
        for (path, values) in inputs {
            let mut next = Vec::new();
            for (choices, bound) in assignments {
                for value in &values {
                    if !self.work.spend(1 + bound.len()) {
                        return None;
                    }
                    if let Some(choices) = join_choices(&self.work, &choices, &value.choices) {
                        let mut bound = bound.clone();
                        bound.push((path, value.value.clone()));
                        next.push((choices, bound));
                    }
                }
            }
            assignments = next;
        }
        let mut scratch = EvalScratch::default();
        let mut result = Vec::new();
        let cost = code.op_count(&mut |_| 1);
        for (choices, bound) in assignments {
            if !self.work.spend(cost) {
                return None;
            }
            let code = code.substitute(&mut |path| {
                Expr::literal(
                    bound
                        .iter()
                        .find(|(id, _)| *id == path)
                        .map_or(Null, |(_, value)| value.clone()),
                )
            });
            push_distinct(
                &self.work,
                &mut result,
                Alternative {
                    value: code.evaluate(&[], None, &mut scratch, None),
                    choices,
                },
            )?;
        }
        Some(result)
    }

    fn type_values(&self, ty: TypeId) -> Option<Vec<UiValue>> {
        let graph = &self.program.type_tables;
        match graph.get_type(ty)? {
            Type::Union(names) => Some(names.iter().map(|name| name.as_str().into()).collect()),
            Type::Scalar(_, ValueKind::Bool) => Some(bool_domain()),
            Type::Scalar(_, ValueKind::Null) => Some(vec![Null]),
            Type::Nullable(ty) => {
                let mut values = self.type_values(*ty)?;
                values.push(Null);
                Some(values)
            }
            Type::Nominal(_) => {
                let (_, Members::Enum(members)) = graph.nominal_type(ty)? else {
                    return None;
                };
                members
                    .iter()
                    .map(|(name, payload)| payload.is_none().then(|| name.as_str().into()))
                    .collect()
            }
            _ => None,
        }
    }

    fn fact_values(
        &self,
        scope: &StyleSite<'_>,
        entry: &Entry,
        #[cfg_attr(not(feature = "source"), allow(unused_variables))]
        id: crate::lowering::types::FactId,
        ty: TypeId,
        #[cfg_attr(not(feature = "source"), allow(unused_variables))] selectors: [&Selector; 2],
    ) -> Option<Domain> {
        let graph = &self.program.type_tables;
        if let Some(values) = self.type_values(ty) {
            return Some(conditioned(scope.frame, expression_identity(entry), values));
        }
        let mut values = Vec::new();
        #[cfg(feature = "source")]
        for value in selectors
            .into_iter()
            .flat_map(|selector| selector.fact_values(id))
        {
            let value = match value {
                AttributeValue::Value(value) => value.clone(),
                AttributeValue::Label(name) => {
                    UiValue::Object(Arc::new([(name.clone(), Null)].into()))
                }
            };
            if !values.contains(&value) {
                values.push(value);
            }
        }
        let mut base = ty;
        if let Some(Type::Nullable(inner)) = graph.get_type(base) {
            base = *inner;
            values.push(Null);
        }
        if let Some((_, Members::Enum(members))) = graph.nominal_type(base) {
            for (name, payload) in members {
                let value = if payload.is_some() {
                    UiValue::Object(Arc::new([(name.clone(), Null)].into()))
                } else {
                    name.as_str().into()
                };
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        } else {
            add_other_value(&mut values, graph.expr_type(base)?.kind);
        }
        Some(conditioned(scope.frame, expression_identity(entry), values))
    }
}

fn bool_domain() -> Vec<UiValue> {
    vec![UiValue::Bool(false), UiValue::Bool(true)]
}

#[cfg(feature = "source")]
fn direct_token(expression: &SyntaxNode, kind: K) -> bool {
    expression
        .children_with_tokens()
        .any(|element| matches!(element, SyntaxElement::Token(token) if token.kind() == kind))
}

#[cfg(feature = "source")]
fn compact_expression(expression: &SyntaxNode) -> SmolStr {
    fn append(node: &SyntaxNode, out: &mut String) {
        for child in node.children_with_tokens() {
            match child {
                SyntaxElement::Token(token) if !token.kind().is_trivia() => {
                    out.push_str(token.text())
                }
                SyntaxElement::Node(node) => append(&node, out),
                _ => {}
            }
        }
    }
    let mut text = String::new();
    append(expression, &mut text);
    text.into()
}

fn expression_identity(entry: &Entry) -> SmolStr {
    match &entry.value {
        PropExpr::Expression(text) | PropExpr::Token(text) => text.clone(),
        _ => format_smolstr!("{:?}", entry.value),
    }
}

fn push_distinct<T: PartialEq>(budget: &Budget, values: &mut Vec<T>, value: T) -> Option<()> {
    if !budget.spend(1 + values.len()) {
        return None;
    }
    if !values.contains(&value) {
        values.push(value);
    }
    Some(())
}

#[cfg(feature = "source")]
fn combine_values(
    budget: &Budget,
    left: &Domain,
    right: &Domain,
    combine: impl Fn(&UiValue, &UiValue) -> UiValue,
) -> Domain {
    let mut values = Vec::new();
    for primary in left {
        for other in right {
            if !budget.spend(1) {
                return Vec::new();
            }
            if let Some(choices) = join_choices(budget, &primary.choices, &other.choices)
                && push_distinct(
                    budget,
                    &mut values,
                    Alternative {
                        choices,
                        value: combine(&primary.value, &other.value),
                    },
                )
                .is_none()
            {
                return Vec::new();
            }
        }
    }
    values
}

fn attribute_values(
    frame: usize,
    subject: SmolStr,
    #[cfg_attr(not(feature = "source"), allow(unused_variables))] name: &str,
    ty: Option<ExprType>,
    #[cfg_attr(not(feature = "source"), allow(unused_variables))] selectors: [&Selector; 2],
) -> Domain {
    let mut values = Vec::new();
    if ty.is_none_or(|ty| ty.nullable || ty.kind == ValueKind::Null) {
        values.push(Null);
    }
    #[cfg(feature = "source")]
    for (_, expected) in selectors
        .into_iter()
        .flat_map(Selector::attributes)
        .filter(|(key, _)| key == name)
    {
        let value = match expected {
            Some(AttributeValue::Value(value)) => value.clone(),
            Some(AttributeValue::Label(name)) => name.as_str().into(),
            None => continue,
        };
        let value = match ty.map(|ty| ty.kind) {
            None => value,
            Some(kind) if ValueKind::from(&value) == kind => value,
            Some(ValueKind::I64) if let Some(number) = value.as_i64() => I64(number),
            Some(ValueKind::U64)
                if let I64(number) = value
                    && let Ok(number) = u64::try_from(number) =>
            {
                UiValue::U64(number)
            }
            _ => continue,
        };
        if !values.contains(&value) {
            values.push(value);
        }
    }
    if ty.is_some_and(|ty| ty.kind == ValueKind::Bool) {
        for value in bool_domain() {
            if !values.contains(&value) {
                values.push(value);
            }
        }
    } else {
        add_other_value(&mut values, ty.map_or(ValueKind::Str, |ty| ty.kind));
    }
    conditioned(frame, subject, values)
}

fn add_other_value(values: &mut Vec<UiValue>, kind: ValueKind) {
    for index in 0..=values.len() {
        let value = match kind {
            ValueKind::Str => format_smolstr!("{index}").as_str().into(),
            ValueKind::I64 => I64(index as i64),
            ValueKind::U64 => UiValue::U64(index as u64),
            ValueKind::F64 => UiValue::F64(index as f64),
            ValueKind::Length => UiValue::Length(fret_core::layout::Length::Px(index as f32)),
            ValueKind::Color => {
                let [r, g, b, a] = (index as u32).to_le_bytes();
                UiValue::Color(fret_render::Color::from_srgb8(r, g, b, a))
            }
            _ => return,
        };
        if !values
            .iter()
            .any(|existing| crate::expr::values_equal(existing, &value))
        {
            values.push(value);
            return;
        }
    }
}

fn site_endpoints(scope: &StyleSite<'_>, name: &str) -> SmallVec<[Endpoint; 2]> {
    let endpoint = |component| Endpoint {
        component,
        name: name.into(),
        scope_file: scope.component_file,
        invocation_scope: scope.frame,
    };
    scope
        .component
        .map(|component| endpoint(component.into()))
        .into_iter()
        .chain(
            scope
                .handle
                .map(|handle| endpoint(format_smolstr!("&{handle}"))),
        )
        .chain(
            scope
                .parts
                .iter()
                .filter(|part| part.target == name)
                .map(|part| part.endpoint.clone()),
        )
        .collect()
}

fn branch_choices(
    budget: &Budget,
    initial: &[Choices],
    domain: &Domain,
    branch: bool,
) -> Vec<Choices> {
    let mut result = Vec::new();
    for initial in initial {
        for alternative in domain {
            if !budget.spend(1) {
                return Vec::new();
            }
            if ((alternative.value == UiValue::Bool(true)) == branch)
                && let Some(choices) = join_choices(budget, initial, &alternative.choices)
                && push_distinct(budget, &mut result, choices).is_none()
            {
                return Vec::new();
            }
        }
    }
    result
}

fn joined_guards(budget: &Budget, initial: &[Choices], choices: &Choices) -> Vec<Choices> {
    initial
        .iter()
        .filter_map(|guard| join_choices(budget, guard, choices))
        .collect()
}

fn add_link_classes(state: &mut NodeStyleState, name: &str, value: &UiValue) {
    if let Some(class) = name.strip_prefix("class:") {
        if *value == UiValue::Bool(true) {
            state.add_classes(class);
        }
    } else if let Some(classes) = value.as_str() {
        state.add_classes(classes);
    }
}

enum SiteField<'a> {
    Class(&'a str),
    Fact(crate::lowering::types::FactId),
    Attribute(&'a str),
}

type RuntimeAttribute<'a> = (&'a str, SmolStr);

fn runtime_attributes(selectors: [&Selector; 2]) -> SmallVec<[RuntimeAttribute<'_>; 2]> {
    let mut keys = SmallVec::<[(&str, Vec<UiValue>); 2]>::new();
    for (name, expected) in selectors.into_iter().flat_map(Selector::attributes) {
        if !runtime_attr(name) {
            continue;
        }
        let index = keys
            .iter()
            .position(|(key, _)| *key == name)
            .unwrap_or_else(|| {
                keys.push((name, Vec::new()));
                keys.len() - 1
            });
        if let Some(value) = expected
            .as_ref()
            .and_then(|expected| runtime_attribute_value(name, expected))
        {
            let value = value.into();
            if !keys[index].1.contains(&value) {
                keys[index].1.push(value);
            }
        }
    }
    keys.into_iter()
        .flat_map(|(name, mut values)| {
            add_other_value(&mut values, ValueKind::Str);
            values
                .into_iter()
                .filter_map(move |value| Some((name, value.as_str()?.into())))
        })
        .collect()
}

struct CoMatch<'a> {
    tag: &'a str,
    selectors: [&'a Selector; 2],
    budget: &'a Budget,
}

impl CoMatch<'_> {
    fn fields(
        &self,
        state: &NodeStyleState,
        fields: &[(SiteField<'_>, Domain)],
        choices: &Choices,
        runtime: &[RuntimeAttribute<'_>],
    ) -> bool {
        if let Some(((field, domain), rest)) = fields.split_first() {
            return domain
                .iter()
                .take_while(|_| self.budget.spend(1))
                .any(|value| {
                    let Some(choices) = join_choices(self.budget, choices, &value.choices) else {
                        return false;
                    };
                    let mut next = state.clone();
                    match field {
                        SiteField::Class(name) => add_link_classes(&mut next, name, &value.value),
                        SiteField::Fact(id) => {
                            Arc::make_mut(next.facts.get_or_insert_with(Arc::default))
                                .insert(*id, value.value.clone());
                        }
                        SiteField::Attribute(name) => {
                            next.attrs.push(((*name).into(), value.value.clone()))
                        }
                    }
                    self.fields(&next, rest, &choices, runtime)
                });
        }
        if !self
            .selectors
            .iter()
            .all(|selector| selector.potentially_matches(self.tag, state))
        {
            return false;
        }
        let watched =
            (self.selectors[0].watched_states() | self.selectors[1].watched_states()).bits();
        let mut state = state.clone();
        successors(Some(watched), |&bits| {
            (bits != 0).then(|| (bits - 1) & watched)
        })
        .take_while(|_| self.budget.spend(1))
        .any(|bits| {
            state.pseudo = PseudoState::from_bits_retain(bits);
            self.runtime_attrs(&state, runtime, &mut SmallVec::new())
        })
    }

    fn runtime_attrs<'a>(
        &self,
        state: &NodeStyleState,
        fields: &'a [RuntimeAttribute<'a>],
        active: &mut SmallVec<[(&'a str, &'a str); 2]>,
    ) -> bool {
        if !self.budget.spend(1) {
            return false;
        }
        if let Some(((name, value), rest)) = fields.split_first() {
            // Each matching value can have its own runtime attribute owner.
            active.push((name, value));
            let matched = self.runtime_attrs(state, rest, active);
            active.pop();
            return matched || self.runtime_attrs(state, rest, active);
        }
        let runtime = |name: &str, expected: Option<&AttributeValue>| {
            active.iter().any(|&(attribute, value)| {
                attribute == name
                    && expected.is_none_or(|expected| {
                        runtime_attribute_value(name, expected) == Some(value)
                    })
            })
        };
        let first = self.selectors[0].matching_tier_with(self.tag, state, runtime);
        first.is_some() && first == self.selectors[1].matching_tier_with(self.tag, state, runtime)
    }
}

#[derive(PartialEq)]
enum EffectSlot<'a> {
    Transition(fret_core::behaviors::MotionProperty),
    Animation(Option<&'a str>),
    Cue(fret_core::input::CueTrigger),
    Exit,
    Layout,
}

impl<'a> From<&'a Effect> for EffectSlot<'a> {
    fn from(effect: &'a Effect) -> Self {
        match effect {
            Effect::Transition(property, _) => Self::Transition(*property),
            Effect::Animation(track, _) => Self::Animation(track.as_deref()),
            Effect::Cue(trigger, _) => Self::Cue(*trigger),
            Effect::Exit(_) => Self::Exit,
            Effect::Layout(_) => Self::Layout,
        }
    }
}

impl EffectSlot<'_> {
    fn name(&self) -> SmolStr {
        match self {
            Self::Transition(property) => format_smolstr!("transition {property:?}"),
            Self::Animation(track) => format_smolstr!("animation {}", track.unwrap_or("default")),
            Self::Cue(trigger) => format_smolstr!("cue {trigger:?}"),
            Self::Exit => "exit animation".into(),
            Self::Layout => "layout-transition".into(),
        }
    }
}

fn overlapping_slot(
    budget: &Budget,
    left: &Rule,
    right: &Rule,
    (tag, spec): (&str, Option<CustomTagSpec>),
    rtl: bool,
) -> Option<SmolStr> {
    for (first, first_effect) in &left.properties {
        for (second, second_effect) in &right.properties {
            if !budget.spend(1) {
                return None;
            }
            match (first_effect, second_effect) {
                (Some(a), Some(b)) => {
                    let slot = EffectSlot::from(a);
                    if slot == EffectSlot::from(b) {
                        return Some(slot.name());
                    }
                    continue;
                }
                (None, None) => {}
                _ => continue,
            }
            let (_, a) = rule_property(tag, spec, &first.tag);
            let (_, b) = rule_property(tag, spec, &second.tag);
            if shorthand_overrides(a, b) {
                return Some(b.into());
            }
            if shorthand_overrides(b, a) {
                return Some(a.into());
            }
            let other = physical_slots(b, rtl);
            if let Some(slot) = physical_slots(a, rtl)
                .into_iter()
                .find(|slot| other.contains(slot))
            {
                return Some(slot);
            }
        }
    }
    None
}

fn physical_slots(name: &str, rtl: bool) -> SmallVec<[SmolStr; 4]> {
    if let Some((group, sides)) = edge_targets(name) {
        return sides
            .map(|(index, side, _)| match (group, index) {
                ("border-width", 0 | 1) => if rtl == (index == 0) {
                    "border-right-width"
                } else {
                    "border-left-width"
                }
                .into(),
                ("padding" | "margin" | "inset", 0 | 1) => {
                    let side = if rtl == (index == 0) { "right" } else { "left" };
                    format_smolstr!("{group}-{side}")
                }
                ("radius", 0) => if rtl {
                    "radius-top-right"
                } else {
                    "radius-top-left"
                }
                .into(),
                ("radius", 1) => if rtl {
                    "radius-top-left"
                } else {
                    "radius-top-right"
                }
                .into(),
                ("radius", 2) => if rtl {
                    "radius-bottom-left"
                } else {
                    "radius-bottom-right"
                }
                .into(),
                ("radius", 3) => if rtl {
                    "radius-bottom-right"
                } else {
                    "radius-bottom-left"
                }
                .into(),
                _ => side.into(),
            })
            .collect();
    }
    match name {
        "transform-origin" => SmallVec::from_iter(["origin-x".into(), "origin-y".into()]),
        "gap" => SmallVec::from_iter(["row-gap".into(), "column-gap".into()]),
        _ => SmallVec::from_iter([name.into()]),
    }
}
