use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, UiBlueprint, UiValue, schema::canonical_property,
};
use fret_syntax::{SyntaxKind as K, SyntaxNode, ast, decode_string_literal};

use super::{
    descendants, literal_bool,
    styles::{forwards_dynamic_style, forwards_props, has_class, style_visible},
    text,
};
use crate::semantic::index::{child, key, trimmed};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Match {
    Never,
    Possible,
    Certain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Atom {
    Tag(String),
    Handle(String),
    Class(String),
    State(String),
    Attribute(String, Option<String>),
}

impl Atom {
    fn implies(&self, other: &Self) -> bool {
        self == other
            || matches!((self, other), (Self::Attribute(a, _), Self::Attribute(b, None)) if a == b)
    }

    fn conflicts(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Tag(a), Self::Tag(b)) | (Self::Handle(a), Self::Handle(b)) => a != b,
            // Disabling a node cancels its press capture and clears :active.
            (Self::State(a), Self::State(b)) => matches!(
                (a.as_str(), b.as_str()),
                ("active", "disabled")
                    | ("disabled", "active")
                    | ("starting", "ending")
                    | ("ending", "starting")
            ),
            (Self::Attribute(a, Some(one)), Self::Attribute(b, Some(two))) => a == b && one != two,
            _ => false,
        }
    }

    fn matches(&self, node: &BlueprintNode) -> Match {
        use Match as M;
        match self {
            Self::Tag(name) => definite(node.tag == name),
            Self::Handle(name) => {
                definite(text(node.prop("@handle").or_else(|| node.prop("id"))) == Some(name))
            }
            Self::Class(name) => {
                let toggle = node.prop(&format!("class:{name}"));
                if has_class(node, name) || literal_bool(toggle, true) {
                    M::Certain
                } else if toggle.is_some_and(|entry| !literal_bool(Some(entry), false))
                    || node
                        .prop("class")
                        .is_some_and(|entry| !matches!(entry.value, PropExpr::Literal(_)))
                    || node
                        .entries
                        .iter()
                        .any(|entry| entry.name.is_none() && entry.as_str() == Some("...rest"))
                {
                    M::Possible
                } else {
                    M::Never
                }
            }
            Self::Attribute(name, expected) => {
                let authored = node
                    .prop(&format!("@fact:{name}"))
                    .or_else(|| node.prop(name));
                match (authored.map(|entry| &entry.value), expected) {
                    (Some(_), None) => M::Certain,
                    (Some(PropExpr::Literal(value)), Some(expected)) => {
                        let result = value.as_str().map_or_else(
                            || match value {
                                UiValue::Bool(flag) => Some(flag.to_string()),
                                UiValue::Null => Some("null".into()),
                                _ => None,
                            },
                            |value| Some(value.to_owned()),
                        );
                        match result {
                            Some(value) if value == *expected => M::Certain,
                            Some(_) if !name.starts_with("data-") => M::Never,
                            _ => M::Possible,
                        }
                    }
                    _ => M::Possible,
                }
            }
            Self::State(_) => M::Possible,
        }
    }

    fn is_presence(&self) -> bool {
        matches!(self, Self::State(state) if matches!(state.as_str(), "starting" | "ending" | "exiting" | "open"))
            || matches!(self, Self::Attribute(name, _) if name == "data-state")
    }
}

fn definite(matches: bool) -> Match {
    if matches {
        Match::Certain
    } else {
        Match::Never
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Selector {
    endpoint: Option<(String, String)>,
    positive: Vec<Atom>,
    any_of: Vec<Vec<Vec<Atom>>>,
    excluded: Vec<Vec<Atom>>,
    refined: bool,
}

impl Selector {
    fn could_target_projected_node(&self, node: &BlueprintNode) -> bool {
        let could_match = |atom: &Atom| match atom {
            Atom::Tag(_) | Atom::Handle(_) => atom.matches(node) != Match::Never,
            Atom::Class(_) => {
                atom.matches(node) != Match::Never
                    || forwards_dynamic_style(node)
                    || forwards_props(node)
            }
            _ => true,
        };
        self.endpoint.is_none()
            && self.positive.iter().all(could_match)
            && self
                .any_of
                .iter()
                .all(|arms| arms.iter().any(|arm| arm.iter().all(could_match)))
    }

    fn load(head: Option<&str>, style: &BlueprintNode) -> Option<Self> {
        let mut result = Self::default();
        if let Some(head) = head {
            result.add(head)?;
        }
        for nested in style
            .entries
            .iter()
            .filter(|entry| entry.name.as_deref() == Some("@predicates"))
        {
            result.add(nested.as_str()?)?;
            result.refined = true;
        }
        Some(result)
    }

    fn add(&mut self, fragment: &str) -> Option<()> {
        let parse = fret_syntax::parse_selector(fragment);
        if !parse.is_ok() {
            return None;
        }
        let root = child(&parse.root(), K::Selector)?;
        let mut atoms = flat_atoms(&root)?;
        if let Some(part) = child(&root, K::PartTail) {
            let owner = atoms
                .iter()
                .find_map(|atom| match atom {
                    Atom::Tag(name) => Some(name.clone()),
                    Atom::Handle(name) => Some(format!("&{name}")),
                    _ => None,
                })
                .unwrap_or_default();
            self.endpoint = Some((owner, trimmed(&key(&part)?).0.into()));
            atoms.retain(|atom| !matches!(atom, Atom::Tag(_) | Atom::Handle(_)));
        }
        self.positive.extend(atoms);
        for predicate in root.children().filter(|node| node.kind() == K::PredFn) {
            let alternatives = || {
                predicate
                    .children()
                    .filter(|node| node.kind() == K::FlatSelector)
            };
            match ast::token(&predicate, K::Ident)?.text() {
                "not" => {
                    for alternative in alternatives() {
                        self.excluded.push(flat_atoms(&alternative)?);
                    }
                }
                "is" => {
                    let mut arms = alternatives()
                        .map(|arm| flat_atoms(&arm))
                        .collect::<Option<Vec<_>>>()?;
                    if arms.len() == 1 {
                        self.positive.append(&mut arms[0]);
                    } else {
                        self.any_of.push(arms);
                    }
                }
                _ => return None,
            }
            self.refined = true;
        }
        let indexable = self.endpoint.is_some()
            || self
                .positive
                .iter()
                .any(|atom| matches!(atom, Atom::Tag(_) | Atom::Class(_) | Atom::Handle(_)));
        self.refined |=
            !indexable || self.positive.len() + usize::from(self.endpoint.is_some()) > 1;
        Some(())
    }

    pub(super) fn state(&self, name: &str) -> bool {
        self.positive
            .iter()
            .any(|atom| matches!(atom, Atom::State(state) if state == name))
    }

    pub(super) fn data_state(&self, name: &str) -> bool {
        self.positive.iter().any(|atom| {
            matches!(atom, Atom::Attribute(key, Some(value)) if key == "data-state" && value == name)
        })
    }

    fn indicator_label(atom: &Atom) -> Option<&'static str> {
        match atom {
            Atom::Attribute(name, value)
                if name == "data-active" && value.as_deref() == Some("true") =>
            {
                Some(r#"[data-active="true"]"#)
            }
            Atom::Attribute(name, value)
                if name == "data-current" && value.as_deref() == Some("true") =>
            {
                Some(r#"[data-current="true"]"#)
            }
            Atom::Attribute(name, value)
                if name == "aria-current" && value.as_deref() != Some("false") =>
            {
                Some("[aria-current]")
            }
            Atom::State(state) if state == "focus-visible" => Some(":focus-visible"),
            Atom::State(state) if state == "checked" => Some(":checked"),
            Atom::State(state) if state == "selected" => Some(":selected"),
            _ => None,
        }
    }

    fn indicator_atom(atom: &Atom) -> bool {
        Self::indicator_label(atom).is_some()
    }

    fn interactive_atom(atom: &Atom) -> bool {
        matches!(atom, Atom::State(state) if matches!(state.as_str(), "active" | "hover" | "drag-over" | "disabled" | "focus-visible"))
    }

    pub(super) fn presence_poses(&self) -> impl Iterator<Item = Self> + '_ {
        self.poses_for(Atom::is_presence)
    }

    pub(super) fn active_poses(&self) -> impl Iterator<Item = Self> + '_ {
        self.poses_for(|atom| matches!(atom, Atom::State(state) if state == "active"))
            .filter(|pose| pose.state("active") && !pose.state("disabled"))
    }

    pub(super) fn targets_node(&self, node: &BlueprintNode) -> bool {
        if let Some((_, name)) = &self.endpoint
            && node.prop(&format!("@export-part:{name}")).is_none()
        {
            return false;
        }
        self.positive
            .iter()
            .filter(|atom| matches!(atom, Atom::Tag(_) | Atom::Handle(_) | Atom::Class(_)))
            .all(|atom| atom.matches(node) == Match::Certain)
    }

    fn poses_for(&self, predicate: fn(&Atom) -> bool) -> impl Iterator<Item = Self> + '_ {
        std::iter::once(self.clone()).chain(self.any_of.iter().enumerate().flat_map(
            move |(group, arms)| {
                arms.iter()
                    .filter(move |arm| arm.iter().any(predicate))
                    .filter_map(move |arm| {
                        let mut pose = self.clone();
                        pose.any_of.remove(group);
                        pose.positive.extend(arm.iter().cloned());
                        pose.conditions_possible(&[]).then_some(pose)
                    })
            },
        ))
    }

    pub(super) fn without_presence(&self) -> Self {
        let mut result = self.clone();
        result.positive.retain(|atom| !atom.is_presence());
        result.any_of.retain_mut(|arms| {
            for arm in &mut *arms {
                arm.retain(|atom| !atom.is_presence());
            }
            !arms.iter().any(Vec::is_empty)
        });
        result
    }

    fn matches(&self, node: &BlueprintNode) -> Match {
        self.matches_with(node, |atom| atom.matches(node))
    }

    fn matches_in_rtl(&self, node: &BlueprintNode) -> Match {
        self.matches_with(node, |atom| match atom {
            Atom::State(name) if name == "rtl" => Match::Certain,
            _ => atom.matches(node),
        })
    }

    fn matches_with(&self, node: &BlueprintNode, atom_match: impl Fn(&Atom) -> Match) -> Match {
        let atoms_match = |atoms: &[Atom]| {
            atoms
                .iter()
                .map(&atom_match)
                .min()
                .unwrap_or(Match::Certain)
        };
        let mut result = atoms_match(&self.positive);
        if let Some((_, name)) = &self.endpoint {
            if node.prop(&format!("@export-part:{name}")).is_none() {
                return Match::Never;
            }
            result = result.min(Match::Possible);
        }
        for arms in &self.any_of {
            let matched = arms
                .iter()
                .map(|arm| atoms_match(arm))
                .max()
                .unwrap_or(Match::Never);
            result = result.min(matched);
        }
        for excluded in &self.excluded {
            result = result.min(match atoms_match(excluded) {
                Match::Certain => Match::Never,
                Match::Possible => Match::Possible,
                Match::Never => Match::Certain,
            });
        }
        result
    }

    pub(super) fn matches_on(&self, node: &BlueprintNode) -> bool {
        self.matches(node) == Match::Certain
    }

    pub(super) fn could_match_on(&self, node: &BlueprintNode) -> bool {
        self.matches(node) != Match::Never
    }

    fn same_target(&self, other: &Self, local: bool) -> bool {
        if self.endpoint.is_some() || other.endpoint.is_some() {
            return self.endpoint == other.endpoint;
        }
        local
            || self.positive.iter().any(|atom| {
                matches!(atom, Atom::Tag(_) | Atom::Class(_) | Atom::Handle(_))
                    && other.positive.contains(atom)
            })
    }

    fn intersection(&self, other: &Self) -> Option<Self> {
        let mut result = self.clone();
        result.positive.extend(other.positive.iter().cloned());
        result.any_of.extend(other.any_of.iter().cloned());
        result.excluded.extend(other.excluded.iter().cloned());
        (result.conditions_possible(&[])
            && result
                .any_of
                .iter()
                .all(|arms| arms.iter().any(|arm| result.conditions_possible(arm))))
        .then_some(result)
    }

    fn conditions_possible(&self, extra: &[Atom]) -> bool {
        let positive = || self.positive.iter().chain(extra);
        !positive().any(|atom| positive().any(|other| atom.conflicts(other)))
            && !self.excluded.iter().any(|atoms| {
                atoms
                    .iter()
                    .all(|atom| positive().any(|other| other.implies(atom)))
            })
    }

    fn requires(&self, atoms: &[Atom]) -> bool {
        atoms
            .iter()
            .all(|atom| self.positive.iter().any(|required| required.implies(atom)))
    }

    fn data_active(&self) -> bool {
        self.positive
            .iter()
            .any(|atom| matches!(atom, Atom::Attribute(name, Some(value)) if name == "data-active" && value == "true"))
    }

    pub(super) fn implies(&self, other: &Self) -> bool {
        (other.endpoint.is_none() || other.endpoint == self.endpoint)
            && self.requires(&other.positive)
            && other
                .any_of
                .iter()
                .all(|arms| self.any_of.contains(arms) || arms.iter().any(|arm| self.requires(arm)))
            && other.excluded.iter().all(|atoms| {
                atoms.iter().any(|atom| {
                    self.positive
                        .iter()
                        .any(|positive| positive.conflicts(atom))
                }) || self.excluded.iter().any(|excluded| {
                    excluded
                        .iter()
                        .all(|atom| atoms.iter().any(|other| other.implies(atom)))
                })
            })
    }

    fn losing_state(&self, later: &Self) -> Option<&'static str> {
        if self.data_active() && later.state("focus-visible") && !later.data_active() {
            return Some(r#"[data-active="true"]"#);
        }
        if self.state("focus-visible") && later.data_active() && !later.state("focus-visible") {
            return Some(":focus-visible");
        }
        if ["hover", "open", "selected"]
            .into_iter()
            .any(|state| later.state(state))
            || later.positive.iter().any(|atom| {
                matches!(atom,
                    Atom::Class(name) if name == "selected"
                )
            })
            || later.positive.iter().any(|atom| {
                matches!(atom,
                    Atom::Attribute(name, Some(value))
                    if (name == "data-selected" && value == "true")
                        || (name == "data-state" && value == "selected")
                )
            })
        {
            for (state, selector) in [
                ("disabled", ":disabled"),
                ("active", ":active"),
                ("drag-over", ":drag-over"),
            ] {
                if self.state(state) && !later.state(state) {
                    return Some(selector);
                }
            }
        }
        (self.state("active")
            && later.state("active")
            && self.requires(&later.positive)
            && !later.requires(&self.positive))
        .then_some(":active")
    }
}

fn flat_atoms(node: &SyntaxNode) -> Option<Vec<Atom>> {
    let mut atoms = Vec::new();
    let mut names = Vec::new();
    for item in node.children() {
        let name = || key(&item).map(|key| trimmed(&key).0.to_owned());
        atoms.push(match item.kind() {
            K::SelectorName => {
                names.push(ast::token(&item, K::Ident)?.text().to_owned());
                continue;
            }
            K::Ref => Atom::Handle(ast::token(&item, K::Ident)?.text().into()),
            K::ClassSelector => Atom::Class(name()?),
            K::StateSelector => Atom::State(name()?),
            K::Attribute => {
                let mut tail = item
                    .children_with_tokens()
                    .filter(|item| !item.kind().is_trivia())
                    .skip_while(|item| item.kind() != K::Eq);
                let expected = if tail.next().is_some() {
                    let tokens = tail
                        .take_while(|item| item.kind() != K::RBracket)
                        .map(|item| item.text().to_owned())
                        .collect::<String>();
                    Some(decode_string_literal(&tokens).unwrap_or(tokens))
                } else {
                    None
                };
                Atom::Attribute(name()?, expected)
            }
            K::PredFn | K::PartTail => continue,
            _ => return None,
        });
    }
    if !names.is_empty() {
        atoms.push(Atom::Tag(names.join("::")));
    }
    Some(atoms)
}

#[derive(Debug)]
pub(super) struct Rule<'a> {
    pub(super) node: &'a BlueprintNode,
    selectors: Vec<Selector>,
    layer: u8,
}

impl<'a> Rule<'a> {
    fn new(node: &'a BlueprintNode) -> Self {
        let mut heads = node
            .entries
            .iter()
            .filter(|entry| entry.name.is_none())
            .peekable();
        let selectors = if heads.peek().is_some() {
            heads
                .filter_map(|head| Selector::load(head.as_str(), node))
                .collect()
        } else {
            Selector::load(None, node).into_iter().collect()
        };
        let layer = match text(node.prop("layer")) {
            Some("reset") => 0,
            Some("base") => 1,
            Some("overrides") => 3,
            _ => 2,
        };
        Self {
            node,
            selectors,
            layer,
        }
    }

    pub(super) fn property(&self, name: &str) -> Option<&'a BlueprintEntry> {
        let name = canonical_property("", name);
        self.node
            .children
            .iter()
            .rev()
            .find(|prop| canonical_property("", &prop.tag) == name)?
            .arg(0)
    }
}

/// Resolves a private direct selector to a single possible declaration. States and
/// negation cannot prove identity, and forwarded parts require call-site analysis.
pub(super) fn unique_projection_target<'a>(
    style: &BlueprintNode,
    owner: Option<&'a BlueprintNode>,
    index: &StyleIndex<'a>,
) -> Option<&'a BlueprintNode> {
    if style.exported {
        return None;
    }
    let rule = Rule::new(style);
    if rule.selectors.is_empty()
        || rule
            .selectors
            .iter()
            .any(|selector| selector.endpoint.is_some())
    {
        return None;
    }
    let matches = |node: &&BlueprintNode| {
        style_visible(style, node)
            && rule
                .selectors
                .iter()
                .any(|selector| selector.could_target_projected_node(node))
    };
    if let Some(owner) = owner {
        return matches(&owner).then_some(owner);
    }
    let mut matching = index.nodes().filter(matches);
    let target = matching.next()?;
    matching.next().is_none().then_some(target)
}

fn rules(nodes: &[BlueprintNode]) -> Vec<Rule<'_>> {
    nodes
        .iter()
        .filter(|node| node.tag == "style")
        .map(Rule::new)
        .collect()
}

#[derive(Debug)]
pub(super) struct StyleIndex<'a> {
    shared: Vec<Rule<'a>>,
    themed: Vec<Vec<Rule<'a>>>,
    nodes: Vec<&'a BlueprintNode>,
}

impl<'a> StyleIndex<'a> {
    pub(super) fn new(blueprint: &'a UiBlueprint) -> Self {
        Self {
            shared: rules(&blueprint.declarations),
            themed: blueprint
                .declarations("theme")
                .map(|theme| rules(&theme.children))
                .collect(),
            nodes: descendants(&blueprint.declarations).collect(),
        }
    }

    pub(super) fn collisions(&self) -> impl Iterator<Item = Collision<'a>> + '_ {
        std::iter::once(&self.shared)
            .chain(&self.themed)
            .flat_map(|rules| collisions(rules, None, &self.nodes))
    }

    pub(super) fn state_conflicts(&self) -> impl Iterator<Item = Collision<'a>> + '_ {
        std::iter::once(&self.shared)
            .chain(&self.themed)
            .flat_map(|rules| state_conflicts(rules, None, &self.nodes))
    }

    pub(super) fn nodes(&self) -> impl Iterator<Item = &'a BlueprintNode> + '_ {
        self.nodes.iter().copied()
    }

    pub(super) fn private_class_heads(&self) -> impl Iterator<Item = (u32, &str)> {
        self.shared
            .iter()
            .filter(|rule| !rule.node.exported)
            .flat_map(|rule| {
                rule.selectors.iter().flat_map(move |selector| {
                    selector.positive.iter().filter_map(move |atom| match atom {
                        Atom::Class(name) => Some((rule.node.span.file_id, name.as_str())),
                        _ => None,
                    })
                })
            })
    }

    pub(super) fn class_rules(&self) -> impl Iterator<Item = (&'a BlueprintNode, bool, &str)> {
        self.shared
            .iter()
            .map(|rule| (rule, false))
            .chain(self.themed.iter().flatten().map(|rule| (rule, true)))
            .flat_map(|(rule, themed)| {
                rule.selectors.iter().flat_map(move |selector| {
                    selector
                        .positive
                        .iter()
                        .chain(selector.any_of.iter().flatten().flatten())
                        .filter_map(move |atom| match atom {
                            Atom::Class(name) => Some((rule.node, themed, name.as_str())),
                            _ => None,
                        })
                })
            })
    }

    pub(super) fn for_node(&self, node: &'a BlueprintNode) -> NodeStyles<'a, '_> {
        NodeStyles {
            index: self,
            node,
            local: rules(&node.children),
        }
    }
}

pub(super) struct NodeStyles<'a, 'index> {
    index: &'index StyleIndex<'a>,
    node: &'a BlueprintNode,
    local: Vec<Rule<'a>>,
}

type Rank = (u8, u8, bool, usize);

impl<'a> NodeStyles<'a, '_> {
    pub(super) fn collisions(&self) -> Vec<Collision<'a>> {
        collisions(&self.local, Some(self.node), &[])
    }

    pub(super) fn state_conflicts(&self) -> Vec<Collision<'a>> {
        state_conflicts(&self.local, Some(self.node), &[])
    }

    pub(super) fn dead_local_selectors(&self) -> impl Iterator<Item = &'a BlueprintEntry> + '_ {
        self.local.iter().filter_map(|rule| {
            if rule.node.exported
                || rule.selectors.is_empty()
                || rule.selectors.iter().any(|selector| {
                    selector.endpoint.is_some() || selector.could_match_on(self.node)
                })
            {
                return None;
            }
            rule.node.prop("@predicates").or_else(|| rule.node.arg(0))
        })
    }

    fn matching<'view, T: Copy + 'view>(
        &'view self,
        select: impl Fn(&'view Rule<'a>) -> Option<T> + 'view,
    ) -> impl Iterator<Item = (Rank, Match, T, &'view Selector)> + 'view {
        let applicable = |(origin, rule): (u8, &Rule<'a>)| {
            origin != 0 || rule.node.exported || rule.node.span.file_id == self.node.span.file_id
        };
        self.index
            .shared
            .iter()
            .map(|rule| (0, rule))
            .chain(self.index.themed.iter().flatten().map(|rule| (1, rule)))
            .chain(self.local.iter().map(|rule| (2, rule)))
            .filter(move |&pair| applicable(pair))
            .enumerate()
            .filter_map(move |(order, (origin, rule))| Some((order, origin, rule, select(rule)?)))
            .flat_map(move |(order, origin, rule, value)| {
                rule.selectors.iter().filter_map(move |selector| {
                    let matches = selector.matches(self.node);
                    (matches != Match::Never).then_some((
                        (
                            rule.layer,
                            origin,
                            selector.refined,
                            if origin == 1 { usize::MAX } else { order },
                        ),
                        if origin == 1 {
                            Match::Possible
                        } else {
                            matches
                        },
                        value,
                        selector,
                    ))
                })
            })
    }

    pub(super) fn has_local_class_rule(&self, class: &str) -> bool {
        self.local.iter().any(|rule| {
            rule.selectors.iter().any(|selector| {
                selector
                    .positive
                    .iter()
                    .chain(selector.any_of.iter().flatten().flatten())
                    .any(|atom| matches!(atom, Atom::Class(name) if name == class))
            })
        })
    }

    pub(super) fn matching_rules(&self) -> impl Iterator<Item = (&Rule<'a>, &Selector)> {
        self.matching(Some)
            .map(|(_, _, rule, selector)| (rule, selector))
    }

    pub(super) fn has_fixed_property(&self, name: &str) -> bool {
        fixed_property(self.node, name).is_some()
    }

    pub(super) fn could_supply(
        &self,
        name: &str,
        predicate: impl Fn(&BlueprintEntry) -> bool,
    ) -> bool {
        if let Some(fixed) = fixed_property(self.node, name) {
            return predicate(fixed);
        }
        self.could_style(name, predicate)
    }

    pub(super) fn could_style(
        &self,
        name: &str,
        predicate: impl Fn(&BlueprintEntry) -> bool,
    ) -> bool {
        self.matching(|rule| rule.property(name))
            .any(|(_, _, entry, _)| predicate(entry))
    }

    pub(super) fn definitely_styles(&self, name: &str) -> bool {
        self.matching(|rule| rule.property(name))
            .any(|(_, _, _, selector)| selector.matches(self.node) == Match::Certain)
    }

    pub(super) fn definite_property(&self, name: &str) -> Option<&'a BlueprintEntry> {
        self.property_in_pose(name, None)
    }

    pub(super) fn property_in_rtl(&self, name: &str) -> Option<&'a BlueprintEntry> {
        if let Some(fixed) = fixed_property(self.node, name) {
            return Some(fixed);
        }
        winning_property(|| {
            self.matching(|rule| rule.property(name))
                .filter_map(|(rank, _, entry, selector)| {
                    let matches = selector.matches_in_rtl(self.node);
                    (matches != Match::Never).then_some((
                        rank,
                        rank.1 != 1 && matches == Match::Certain,
                        entry,
                    ))
                })
        })
    }

    pub(super) fn could_supply_in_rtl(&self, name: &str) -> bool {
        self.has_fixed_property(name)
            || self
                .matching(|rule| rule.property(name))
                .any(|(_, _, _, selector)| selector.matches_in_rtl(self.node) != Match::Never)
    }

    fn property_in_pose(&self, name: &str, pose: Option<&Selector>) -> Option<&'a BlueprintEntry> {
        if let Some(fixed) = fixed_property(self.node, name) {
            return Some(fixed);
        }
        winning_property(|| {
            self.matching(|rule| rule.property(name)).filter_map(
                |(rank, matches, entry, selector)| {
                    let mut certain = matches == Match::Certain;
                    if let Some(pose) = pose {
                        selector.intersection(pose)?;
                        certain |= rank.1 != 1 && pose.implies(selector);
                    }
                    Some((rank, certain, entry))
                },
            )
        })
    }

    pub(super) fn rtl_rotation_rules(&self) -> impl Iterator<Item = &'a BlueprintEntry> + '_ {
        self.matching(|rule| rule.property("rotation"))
            .filter_map(|(_, _, entry, selector)| {
                selector
                    .poses_for(|atom| matches!(atom, Atom::State(name) if name == "rtl"))
                    .filter(|pose| {
                        pose.state("rtl")
                            && pose.conditions_possible(&[])
                            && pose.could_match_on(self.node)
                    })
                    .any(|pose| {
                        self.property_in_pose("rotation", Some(&pose))
                            .is_some_and(|winner| std::ptr::eq(winner, entry))
                            && literal_bool(self.property_in_pose("mirror-rtl", Some(&pose)), true)
                    })
                    .then_some(entry)
            })
    }

    pub(super) fn mirrored_rtl_rotation(&self) -> Option<&'a BlueprintEntry> {
        let pose = Selector {
            positive: vec![Atom::State("rtl".into())],
            ..Selector::default()
        };
        literal_bool(self.property_in_pose("mirror-rtl", Some(&pose)), true)
            .then(|| self.property_in_pose("rotation", Some(&pose)))
            .flatten()
    }

    // Fixed timing wins over style timing. For style rules, use the last ranked
    // transition whose selectors are guaranteed in the pose under inspection.
    pub(super) fn has_transition_in_pose(&self, name: &str, pose: &Selector) -> bool {
        if let Some(animated) = positive_transition(self.node, name) {
            return animated;
        }
        let candidates = || {
            self.matching(|rule| positive_transition(rule.node, name))
                .filter_map(|(rank, matches, animated, selector)| {
                    selector.intersection(pose)?;
                    let certain =
                        matches == Match::Certain || (rank.1 != 1 && pose.implies(selector));
                    Some((rank, certain, animated))
                })
        };
        let Some((rank, _, animated)) = candidates()
            .filter(|(_, certain, _)| *certain)
            .max_by_key(|(rank, _, _)| *rank)
        else {
            return false;
        };
        animated && candidates().all(|(other, _, animated)| other <= rank || animated)
    }
}

fn winning_property<'a, I>(properties: impl Fn() -> I) -> Option<&'a BlueprintEntry>
where
    I: Iterator<Item = (Rank, bool, &'a BlueprintEntry)>,
{
    let (rank, _, winner) = properties()
        .filter(|(_, certain, _)| *certain)
        .max_by_key(|(rank, _, _)| *rank)?;
    properties()
        .all(|(other, _, entry)| other <= rank || entry.value == winner.value)
        .then_some(winner)
}

fn positive_transition(node: &BlueprintNode, name: &str) -> Option<bool> {
    let duration = node
        .children
        .iter()
        .rfind(|node| {
            node.tag == "transition"
                && text(node.arg(0)).is_some_and(|prop| canonical_property("", prop) == name)
        })?
        .arg(1)?;
    Some(matches!(duration.value, PropExpr::Literal(UiValue::F64(ms)) if ms > 0.0))
}

fn fixed_property<'a>(node: &'a BlueprintNode, name: &str) -> Option<&'a BlueprintEntry> {
    let name = canonical_property(&node.tag, name);
    node.entries.iter().rev().find(|entry| {
        entry
            .name
            .as_deref()
            .is_some_and(|key| canonical_property(&node.tag, key) == name)
    })
}

pub(super) struct Collision<'a> {
    pub(super) earlier: &'a BlueprintNode,
    pub(super) later: &'a BlueprintNode,
    pub(super) state: &'static str,
    pub(super) properties: Vec<&'static str>,
}

const INDICATORS: &[&str] = &[
    "border-color",
    "border-width",
    "outline-color",
    "outline-width",
    "outline-offset",
    "ring-color",
    "ring-width",
    "ring-offset",
    "inset-shadow-color",
    "inset-shadow-spread",
];

fn state_conflicts<'a>(
    rules: &[Rule<'a>],
    owner: Option<&BlueprintNode>,
    nodes: &[&BlueprintNode],
) -> Vec<Collision<'a>> {
    let mut results = Vec::new();
    for (order, later) in rules.iter().enumerate() {
        let next_poses: Vec<_> = later
            .selectors
            .iter()
            .filter(|selector| selector.refined)
            .flat_map(|selector| selector.poses_for(Selector::interactive_atom))
            .filter(|pose| pose.positive.iter().any(Selector::interactive_atom))
            .collect();
        if next_poses.is_empty() || !INDICATORS.iter().any(|name| later.property(name).is_some()) {
            continue;
        }
        for (_, earlier) in rules.iter().enumerate().filter(|(index, rule)| {
            (rule.layer, *index) < (later.layer, order)
                && (rule.node.span.file_id == later.node.span.file_id || rule.node.exported)
        }) {
            let mut properties = Vec::new();
            let mut protected = None;
            let changed: Vec<_> = INDICATORS
                .iter()
                .copied()
                .filter(|name| {
                    earlier
                        .property(name)
                        .zip(later.property(name))
                        .is_some_and(|(old, new)| old.value != new.value)
                })
                .collect();
            if changed.is_empty() {
                continue;
            }
            for prior in earlier
                .selectors
                .iter()
                .filter(|selector| selector.refined)
                .flat_map(|selector| selector.poses_for(Selector::indicator_atom))
            {
                for next in &next_poses {
                    let Some(state) = prior.positive.iter().find_map(|atom| {
                        let label = Selector::indicator_label(atom)?;
                        if next.requires(std::slice::from_ref(atom)) {
                            return None;
                        }
                        if matches!(label, ":selected" | ":checked")
                            && (next.state("focus-visible")
                                || next.state("disabled")
                                || next.state("drag-over")
                                || (label == ":checked" && next.state("indeterminate")))
                        {
                            return None;
                        }
                        Some(label)
                    }) else {
                        continue;
                    };
                    if !prior.same_target(next, owner.is_some()) {
                        continue;
                    }
                    let Some(overlap) = prior.intersection(next) else {
                        continue;
                    };
                    if owner.is_some_and(|node| node.tag != "use" && !overlap.could_match_on(node))
                    {
                        continue;
                    }
                    for &name in &changed {
                        if properties.contains(&name)
                            || fixed_on_targets(earlier, later, &overlap, owner, nodes, name)
                            || later_resolves(rules, order, later, &overlap, name)
                        {
                            continue;
                        }
                        protected.get_or_insert(state);
                        properties.push(name);
                    }
                }
            }
            if let Some(state) = protected {
                results.push(Collision {
                    earlier: earlier.node,
                    later: later.node,
                    state,
                    properties,
                });
            }
        }
    }
    results
}

fn fixed_on_targets(
    earlier: &Rule<'_>,
    later: &Rule<'_>,
    overlap: &Selector,
    owner: Option<&BlueprintNode>,
    nodes: &[&BlueprintNode],
    name: &str,
) -> bool {
    if let Some(node) = owner {
        return node.tag != "use" && fixed_property(node, name).is_some();
    }
    if overlap.endpoint.is_some() {
        return false;
    }
    let mut matching = nodes
        .iter()
        .copied()
        .filter(|node| {
            style_visible(earlier.node, node)
                && style_visible(later.node, node)
                && overlap.could_match_on(node)
        })
        .peekable();
    matching.peek().is_some() && matching.all(|node| fixed_property(node, name).is_some())
}

fn later_resolves(
    rules: &[Rule<'_>],
    order: usize,
    later: &Rule<'_>,
    overlap: &Selector,
    name: &str,
) -> bool {
    rules.iter().enumerate().any(|(index, rule)| {
        (rule.layer > later.layer || (rule.layer == later.layer && index > order))
            && (rule.node.span.file_id == later.node.span.file_id || rule.node.exported)
            && rule.property(name).is_some()
            && rule.selectors.iter().any(|selector| {
                (rule.layer > later.layer || selector.refined) && overlap.implies(selector)
            })
    })
}

fn collisions<'a>(
    rules: &[Rule<'a>],
    owner: Option<&BlueprintNode>,
    nodes: &[&BlueprintNode],
) -> Vec<Collision<'a>> {
    const PAINT: [(&str, &str, bool); 6] = [
        ("background", "bg", false),
        ("text-color", "color", false),
        ("border-color", "border-color", false),
        ("ring-width", "ring-width", true),
        ("ring-offset", "ring-offset", true),
        ("ring-color", "ring-color", true),
    ];
    let mut results = Vec::new();
    for (order, later) in rules.iter().enumerate().filter(|(_, rule)| {
        PAINT
            .iter()
            .any(|(name, _, _)| rule.property(name).is_some())
    }) {
        for earlier in rules[..order].iter().filter(|rule| {
            rule.layer == later.layer
                && (rule.node.span.file_id == later.node.span.file_id || rule.node.exported)
        }) {
            let mut property_hits = Vec::new();
            let mut state = None;
            for prior in earlier.selectors.iter().filter(|selector| selector.refined) {
                for next in later.selectors.iter().filter(|selector| selector.refined) {
                    let Some(losing) = prior.losing_state(next) else {
                        continue;
                    };
                    if !prior.same_target(next, owner.is_some()) {
                        continue;
                    }
                    let Some(overlap) = prior.intersection(next) else {
                        continue;
                    };
                    if owner.is_some_and(|node| {
                        node.tag != "use" && overlap.matches(node) == Match::Never
                    }) {
                        continue;
                    }
                    for (name, display, focus_ring) in PAINT {
                        if (focus_ring
                            && !matches!(losing, r#"[data-active="true"]"# | ":focus-visible"))
                            || property_hits.contains(&display)
                            || fixed_on_targets(earlier, later, &overlap, owner, nodes, name)
                            || !earlier
                                .property(name)
                                .zip(later.property(name))
                                .is_some_and(|(left, right)| left.value != right.value)
                        {
                            continue;
                        }
                        if later_resolves(rules, order, later, &overlap, name) {
                            continue;
                        }
                        state = Some(losing);
                        property_hits.push(display);
                    }
                }
            }
            if let Some(state) = state {
                results.push(Collision {
                    earlier: earlier.node,
                    later: later.node,
                    state,
                    properties: property_hits,
                });
            }
        }
    }
    results
}
