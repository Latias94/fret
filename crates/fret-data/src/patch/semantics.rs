use std::cell::LazyCell;

use fret_core::{
    NodeId, OccupantEpoch, RemovalCursor, UiTree,
    semantics::{
        A11yChange, A11yCursor, AriaCurrent, LiveRegion, Orientation, SemanticsFlags,
        SemanticsNode, SemanticsNumeric, SemanticsProperties, SemanticsRole, SortDirection,
    },
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{configuration::configuration_link, reconcile::MountChanges};
use crate::{expr::NodeRefEpoch, value::UiValue};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SemanticProperty {
    Role,
    Label,
    Invalid,
    Hidden,
    Expanded,
    Live,
    Orientation,
    ValueNow,
    TestId,
    Placeholder,
    Secret,
    LabelledBy,
    DescribedBy,
    ValueText,
    ErrorMessage,
    Required,
    Busy,
    Sort,
    KeyShortcuts,
    Current,
}

impl SemanticProperty {
    pub(super) const RELATIONS: [Self; 3] =
        [Self::LabelledBy, Self::DescribedBy, Self::ErrorMessage];
    pub(super) const ALL: [Self; 20] = [
        Self::Role,
        Self::Label,
        Self::Invalid,
        Self::Hidden,
        Self::Expanded,
        Self::Live,
        Self::Orientation,
        Self::ValueNow,
        Self::TestId,
        Self::Placeholder,
        Self::Secret,
        Self::LabelledBy,
        Self::DescribedBy,
        Self::ValueText,
        Self::ErrorMessage,
        Self::Required,
        Self::Busy,
        Self::Sort,
        Self::KeyShortcuts,
        Self::Current,
    ];

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Role => "role",
            Self::Label => "aria-label",
            Self::Invalid => "aria-invalid",
            Self::Hidden => "aria-hidden",
            Self::Expanded => "aria-expanded",
            Self::Live => "aria-live",
            Self::Orientation => "aria-orientation",
            Self::ValueNow => "aria-valuenow",
            Self::TestId => "test-id",
            Self::Placeholder => "placeholder",
            Self::Secret => "secret",
            Self::LabelledBy => "labelled-by",
            Self::DescribedBy => "described-by",
            Self::ValueText => "aria-valuetext",
            Self::ErrorMessage => "aria-errormessage",
            Self::Required => "aria-required",
            Self::Busy => "aria-busy",
            Self::Sort => "aria-sort",
            Self::KeyShortcuts => "aria-keyshortcuts",
            Self::Current => "aria-current",
        }
    }
}

#[derive(Debug, Default)]
struct LinkScope {
    targets: FxHashMap<SmolStr, SmallVec<[NodeId; 1]>>,
    sources: FxHashSet<NodeId>,
    visuals: FxHashMap<NodeId, VisualLink>,
}

impl LinkScope {
    fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.targets.is_empty() && self.visuals.is_empty()
    }

    fn queue(&self, changes: &mut MountChanges) {
        for &id in &self.sources {
            if changes
                .props(id)
                .iter()
                .any(|(name, _)| configuration_link(name))
            {
                changes.queue_configuration(id);
            }
            queue_relations(changes, id);
        }
    }
}

fn queue_relations(changes: &mut MountChanges, id: NodeId) {
    for field in SemanticProperty::RELATIONS {
        if changes.prop(id, field.name()).is_some() {
            changes.mark_semantics(id, field);
        }
    }
}

#[derive(Debug)]
pub(super) struct LinkIndex {
    scopes: FxHashMap<usize, LinkScope>,
    members: SparseSecondaryMap<NodeId, LinkMember>,
    removals: Option<RemovalCursor>,
    scope_ids: FxHashMap<usize, usize>,
    claimed: FxHashSet<usize>,
    dirty: FxHashSet<usize>,
    next_scope: usize,
    visuals_active: bool,
    node_ref_epoch: Option<NodeRefEpoch>,
    relation_readers: FxHashMap<usize, FxHashSet<NodeId>>,
    relation_scopes: FxHashMap<NodeId, SmallVec<[usize; 1]>>,
    lexical_targets: FxHashMap<NodeId, OccupantEpoch>,
    target_changes: Option<A11yCursor>,
}

impl Default for LinkIndex {
    fn default() -> Self {
        Self {
            scopes: FxHashMap::default(),
            members: SparseSecondaryMap::new(),
            removals: None,
            scope_ids: FxHashMap::default(),
            claimed: FxHashSet::default(),
            dirty: FxHashSet::default(),
            next_scope: 0,
            visuals_active: true,
            node_ref_epoch: None,
            relation_readers: FxHashMap::default(),
            relation_scopes: FxHashMap::default(),
            lexical_targets: FxHashMap::default(),
            target_changes: None,
        }
    }
}

#[derive(Debug)]
struct LinkMember {
    scope: usize,
    name: Option<SmolStr>,
    source: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct VisualLink {
    source: SmolStr,
    states: fret_core::PseudoState,
}

impl VisualLink {
    pub(super) fn source(&self) -> &str {
        &self.source
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut terms = text.split_ascii_whitespace();
        let source = terms
            .next()?
            .strip_prefix('#')
            .filter(|id| !id.is_empty())?;
        let mut states = fret_core::PseudoState::empty();
        for name in terms {
            let (_, state) = crate::schema::VISUAL_PROJECTION_STATES
                .iter()
                .find(|(key, _)| *key == name)?;
            states |= *state;
        }
        (!states.is_empty()).then(|| Self {
            source: source.into(),
            states,
        })
    }
}

impl LinkIndex {
    pub(super) fn begin_rebuild(
        &mut self,
        epoch: Option<NodeRefEpoch>,
        changes: &mut MountChanges,
    ) {
        self.scope_ids.clear();
        self.claimed.clear();
        self.node_ref_epoch = epoch;
        for (id, _) in self.relation_scopes.drain() {
            queue_relations(changes, id);
        }
        self.relation_readers.clear();
        self.lexical_targets.clear();
    }

    pub(super) fn unbind_visuals(&mut self, tree: &mut UiTree) {
        if std::mem::replace(&mut self.visuals_active, false) {
            for scope in self.scopes.values() {
                for &id in scope.visuals.keys() {
                    tree.unbind_visual_state(id);
                }
            }
        }
    }

    pub(super) fn bind_visuals(&mut self, tree: &mut UiTree) {
        if !std::mem::replace(&mut self.visuals_active, true) {
            for scope in self.scopes.values() {
                Self::bind_scope(scope, tree);
            }
        }
    }

    fn bind_scope(scope: &LinkScope, tree: &mut UiTree) {
        for (&id, link) in &scope.visuals {
            if let Some(source) = Self::named_target(scope, tree, id, &link.source, |_| true) {
                tree.bind_visual_state(source, id, link.states);
            } else {
                tree.unbind_visual_state(id);
            }
        }
    }

    pub(super) fn register(
        &mut self,
        tree: &mut UiTree,
        scope: usize,
        id: NodeId,
        name: Option<&SmolStr>,
        source: bool,
        visual: Option<VisualLink>,
    ) {
        if name.is_none() && !source && visual.is_none() {
            self.unregister(tree, id);
            return;
        }
        let previous = self.members.get(id);
        let scope = *self.scope_ids.entry(scope).or_insert_with(|| {
            if let Some(member) = previous
                && self.claimed.insert(member.scope)
            {
                return member.scope;
            }
            let scope = self.next_scope;
            self.next_scope += 1;
            scope
        });
        if previous.is_some_and(|member| {
            member.scope == scope
                && member.name.as_ref() == name
                && member.source == source
                && self.scopes[&scope].visuals.get(&id) == visual.as_ref()
        }) {
            return;
        }
        self.unregister(tree, id);
        self.members.insert(
            id,
            LinkMember {
                scope,
                name: name.cloned(),
                source,
            },
        );
        self.dirty.insert(scope);
        let links = self.scopes.entry(scope).or_default();
        if let Some(name) = name {
            links.targets.entry(name.clone()).or_default().push(id);
        }
        if source {
            links.sources.insert(id);
        }
        if let Some(visual) = visual {
            links.visuals.insert(id, visual);
        }
    }

    pub(super) fn unregister(&mut self, tree: &mut UiTree, id: NodeId) {
        let Some(member) = self.members.remove(id) else {
            return;
        };
        self.remove_relation_reader(id);
        self.lexical_targets.remove(&id);
        let links = self.scopes.get_mut(&member.scope).expect("live link scope");
        links.sources.remove(&id);
        if let Some(name) = member.name
            && let Some(ids) = links.targets.get_mut(&name)
        {
            ids.retain(|target| *target != id);
            if ids.is_empty() {
                links.targets.remove(&name);
            }
        }
        if links.visuals.remove(&id).is_some() {
            tree.unbind_visual_state(id);
        }
        if links.is_empty() {
            self.scopes.remove(&member.scope);
        }
        self.dirty.insert(member.scope);
    }

    pub(super) fn finish(&mut self, tree: &mut UiTree, changes: &mut MountChanges) {
        self.removals.get_or_insert_with(|| tree.removal_cursor());
        for id in self.dirty.drain() {
            if let Some(readers) = self.relation_readers.get(&id) {
                for &reader in readers {
                    queue_relations(changes, reader);
                }
            }
            if let Some(scope) = self.scopes.get(&id) {
                scope.queue(changes);
                if self.visuals_active {
                    Self::bind_scope(scope, tree);
                }
            }
        }
    }

    pub(super) fn queue_removals(&mut self, tree: &mut UiTree, changes: &mut MountChanges) {
        let Some(cursor) = &mut self.removals else {
            return;
        };
        let removed: SmallVec<[NodeId; 8]> = match tree.drain_removals(cursor) {
            Ok(removed) => removed
                .filter(|&id| self.members.contains_key(id))
                .collect(),
            Err(_) => self
                .members
                .keys()
                .filter(|&id| tree.kind(id).is_none())
                .collect(),
        };
        for id in removed {
            self.unregister(tree, id);
        }
        self.queue_retired_targets(tree, changes);
        self.finish(tree, changes);
    }

    fn queue_retired_targets(&mut self, tree: &UiTree, changes: &mut MountChanges) {
        if self.lexical_targets.is_empty() {
            self.target_changes = None;
            return;
        }
        let Some(cursor) = &mut self.target_changes else {
            return;
        };
        // Occupant retirement publishes a full semantic change even when the node stays in place.
        let updates = cursor.pull(tree);
        let mut queue = |id| {
            let Some(&epoch) = self.lexical_targets.get(&id) else {
                return;
            };
            if tree.occupant_epoch(id) == Some(epoch) {
                return;
            }
            if let Some(member) = self.members.get(id) {
                let scope = member.scope;
                for &reader in &self.scopes[&scope].sources {
                    self.queue_lexical_relations(changes, reader, scope);
                }
                if let Some(readers) = self.relation_readers.get(&scope) {
                    for &reader in readers {
                        self.queue_lexical_relations(changes, reader, scope);
                    }
                }
            }
        };
        match updates {
            Ok(updates) => {
                for (id, change) in updates {
                    if change == A11yChange::Full {
                        queue(id);
                    }
                }
            }
            Err(_) => self.lexical_targets.keys().copied().for_each(queue),
        }
    }

    fn queue_lexical_relations(&self, changes: &mut MountChanges, id: NodeId, scope: usize) {
        for field in SemanticProperty::RELATIONS {
            if changes
                .prop(id, field.name())
                .and_then(|value| self.lexical_target(value))
                .is_some_and(|(target_scope, _)| target_scope == scope)
            {
                changes.mark_semantics(id, field);
            }
        }
    }

    pub(super) fn track_relations(
        &mut self,
        tree: &UiTree,
        id: NodeId,
        fields: &[SemanticProperty],
        changes: &MountChanges,
    ) {
        if self.node_ref_epoch.is_none()
            || !fields
                .iter()
                .any(|field| SemanticProperty::RELATIONS.contains(field))
        {
            return;
        }
        let Some(member) = self.members.get(id) else {
            return;
        };
        let mut scopes = SmallVec::<[_; 1]>::new();
        for field in SemanticProperty::RELATIONS {
            if let Some((scope, name)) = changes
                .prop(id, field.name())
                .and_then(|value| self.lexical_target(value))
            {
                if scope != member.scope && !scopes.contains(&scope) {
                    scopes.push(scope);
                }
                if let Some(target) = self.resolve_lexical_target(tree, id, scope, name)
                    && let Some(epoch) = tree.occupant_epoch(target)
                {
                    self.lexical_targets.entry(target).or_insert(epoch);
                    self.target_changes
                        .get_or_insert_with(|| tree.subscribe_a11y());
                }
            }
        }
        if self
            .relation_scopes
            .get(&id)
            .map_or(&[][..], |scopes| scopes.as_slice())
            == scopes.as_slice()
        {
            return;
        }
        self.remove_relation_reader(id);
        for &scope in &scopes {
            self.relation_readers.entry(scope).or_default().insert(id);
        }
        if !scopes.is_empty() {
            self.relation_scopes.insert(id, scopes);
        }
    }

    fn remove_relation_reader(&mut self, id: NodeId) {
        if let Some(scopes) = self.relation_scopes.remove(&id) {
            for scope in scopes {
                let readers = self
                    .relation_readers
                    .get_mut(&scope)
                    .expect("tracked relation scope");
                readers.remove(&id);
                if readers.is_empty() {
                    self.relation_readers.remove(&scope);
                }
            }
        }
    }

    pub(super) fn resolve(
        &self,
        tree: &UiTree,
        id: NodeId,
        value: Option<&UiValue>,
    ) -> Option<NodeId> {
        self.resolve_where(tree, id, value, |_| true)
    }

    fn resolve_targets(&self, tree: &UiTree, id: NodeId, value: &UiValue) -> SmallVec<[NodeId; 4]> {
        match value.as_str() {
            // Registry migration support. Split only an explicit sequence of `#name` tokens.
            Some(text) if text.starts_with('#') && !text.ends_with(char::is_whitespace) => {
                let terms = text.split_ascii_whitespace();
                if terms
                    .clone()
                    .all(|term| legacy_relation_name(term).is_some())
                {
                    terms
                        .filter_map(legacy_relation_name)
                        .filter_map(|name| self.resolve_name(tree, id, name, |_| true))
                        .collect()
                } else {
                    SmallVec::new()
                }
            }
            _ => self.resolve_relation(tree, id, value).into_iter().collect(),
        }
    }

    fn lexical_target<'a>(&self, value: &'a UiValue) -> Option<(usize, &'a str)> {
        let (scope, name) = self.node_ref_epoch.as_ref()?.target(value)?;
        Some((*self.scope_ids.get(&scope)?, name))
    }

    fn resolve_relation(&self, tree: &UiTree, id: NodeId, value: &UiValue) -> Option<NodeId> {
        if let Some(text) = value.as_str() {
            return self.resolve_name(tree, id, legacy_relation_name(text)?, |_| true);
        }
        self.resolve(tree, id, Some(value))
    }

    fn resolve_lexical_target(
        &self,
        tree: &UiTree,
        id: NodeId,
        scope: usize,
        name: &str,
    ) -> Option<NodeId> {
        let target = Self::named_target(self.scopes.get(&scope)?, tree, id, name, |_| true)?;
        self.lexical_targets
            .get(&target)
            .is_none_or(|&epoch| tree.occupant_epoch(target) == Some(epoch))
            .then_some(target)
    }

    pub(super) fn resolve_where(
        &self,
        tree: &UiTree,
        id: NodeId,
        value: Option<&UiValue>,
        in_scope: impl Fn(NodeId) -> bool,
    ) -> Option<NodeId> {
        let value = value?;
        if let Some((scope, name)) = self.lexical_target(value) {
            return self
                .resolve_lexical_target(tree, id, scope, name)
                .filter(|target| in_scope(*target));
        }
        let name = match value {
            UiValue::Object(reference) => reference.get("@node-ref")?.as_str()?,
            value => value.as_str()?.strip_prefix('#')?,
        };
        self.resolve_name(tree, id, name, in_scope)
    }

    fn resolve_name(
        &self,
        tree: &UiTree,
        id: NodeId,
        name: &str,
        in_scope: impl Fn(NodeId) -> bool,
    ) -> Option<NodeId> {
        let scope = self.scopes.get(&self.members.get(id)?.scope)?;
        Self::named_target(scope, tree, id, name, in_scope)
    }

    fn named_target(
        scope: &LinkScope,
        tree: &UiTree,
        id: NodeId,
        name: &str,
        in_scope: impl Fn(NodeId) -> bool,
    ) -> Option<NodeId> {
        let mut matches = scope
            .targets
            .get(name)?
            .iter()
            .copied()
            .filter(|&id| tree.kind(id).is_some() && in_scope(id));
        let target = matches.next()?;
        (target != id && matches.next().is_none()).then_some(target)
    }
}

fn legacy_relation_name(term: &str) -> Option<&str> {
    term.strip_prefix('#').filter(|name| {
        !name.is_empty() && !name.contains('#') && !name.contains(char::is_whitespace)
    })
}

pub(super) fn apply(
    tree: &mut UiTree,
    id: NodeId,
    fields: &[SemanticProperty],
    changes: &MountChanges,
    links: Option<&LinkIndex>,
    defaults: Option<fn() -> SemanticsNode>,
) -> usize {
    if tree.kind(id).is_none() {
        return 0;
    }
    let defaults = LazyCell::new(|| defaults.map_or_else(SemanticsNode::default, |make| make()));
    let empty_properties = SemanticsProperties::default();
    let defaults_properties =
        LazyCell::new(|| defaults.properties.as_deref().unwrap_or(&empty_properties));
    let mut patched = 0;
    if fields.contains(&SemanticProperty::Placeholder) {
        let hint = changes
            .prop(id, SemanticProperty::Placeholder.name())
            .and_then(UiValue::as_str)
            .map(SmolStr::new)
            .or_else(|| defaults.placeholder.clone());
        patched += usize::from(tree.set_text_placeholder(id, hint));
    }
    if fields.contains(&SemanticProperty::Hidden) {
        let hidden = changes
            .prop(id, SemanticProperty::Hidden.name())
            .and_then(UiValue::as_bool)
            .unwrap_or(false);
        patched += usize::from(tree.set_aria_hidden(id, hidden));
    }
    let mut node = tree.authored_semantics(id).cloned().unwrap_or_default();
    let mut semantics_changed = 0;
    for &field in fields {
        let value = changes.prop(id, field.name());
        let changed = match field {
            SemanticProperty::Role => update(
                &mut node.role,
                value
                    .and_then(UiValue::as_str)
                    .and_then(SemanticsRole::from_name)
                    .unwrap_or_else(|| defaults.role),
            ),
            SemanticProperty::Label => update(
                &mut node.label,
                value
                    .and_then(UiValue::as_str)
                    .map(SmolStr::new)
                    .or_else(|| defaults.label.clone()),
            ),
            SemanticProperty::Invalid | SemanticProperty::Secret => {
                let flag = if field == SemanticProperty::Invalid {
                    SemanticsFlags::INVALID
                } else {
                    SemanticsFlags::SECRET
                };
                let enabled = value
                    .and_then(UiValue::as_bool)
                    .unwrap_or_else(|| defaults.flags.contains(flag));
                let changed = node.flags.contains(flag) != enabled;
                node.flags.set(flag, enabled);
                changed
            }
            SemanticProperty::Expanded => {
                let expansion = SemanticsFlags::EXPANDED | SemanticsFlags::COLLAPSED;
                let flags = match value.and_then(UiValue::as_bool) {
                    Some(true) => SemanticsFlags::EXPANDED,
                    Some(false) => SemanticsFlags::COLLAPSED,
                    None => defaults.flags & expansion,
                };
                let changed = node.flags & expansion != flags;
                node.flags.remove(expansion);
                node.flags.insert(flags);
                changed
            }
            SemanticProperty::Live => update(
                &mut node.live,
                match value.and_then(UiValue::as_str) {
                    Some("polite") => Some(LiveRegion::Polite),
                    Some("assertive") => Some(LiveRegion::Assertive),
                    Some("off") => None,
                    _ => defaults.live,
                },
            ),
            SemanticProperty::Orientation => update(
                &mut node.orientation,
                match value.and_then(UiValue::as_str) {
                    Some("horizontal") => Some(Orientation::Horizontal),
                    Some("vertical") => Some(Orientation::Vertical),
                    _ => defaults.orientation,
                },
            ),
            SemanticProperty::ValueNow => update(
                &mut node.numeric,
                value
                    .and_then(|value| value.as_f64().or_else(|| value.as_i64().map(|n| n as f64)))
                    .filter(|value| value.is_finite())
                    .map(|value| SemanticsNumeric {
                        value: value.clamp(0.0, 100.0),
                        min: 0.0,
                        max: 100.0,
                        step: 0.0,
                    })
                    .or(defaults.numeric),
            ),
            SemanticProperty::TestId => update(
                &mut node.test_id,
                value
                    .and_then(UiValue::as_str)
                    .map(SmolStr::new)
                    .or_else(|| defaults.test_id.clone()),
            ),
            SemanticProperty::Hidden | SemanticProperty::Placeholder => continue,
            SemanticProperty::LabelledBy | SemanticProperty::DescribedBy => {
                let labelled = field == SemanticProperty::LabelledBy;
                match value {
                    None | Some(UiValue::Null) if labelled => {
                        node.set_labelled_by_targets(defaults.labelled_by_targets())
                    }
                    None | Some(UiValue::Null) => {
                        node.set_described_by_targets(defaults.described_by_targets())
                    }
                    Some(value) => {
                        let targets = links.map_or_else(SmallVec::new, |links| {
                            links.resolve_targets(tree, id, value)
                        });
                        if labelled {
                            node.set_labelled_by_targets(targets)
                        } else {
                            node.set_described_by_targets(targets)
                        }
                    }
                }
            }
            SemanticProperty::ValueText => update(
                &mut node.properties_mut().valuetext,
                value
                    .and_then(UiValue::as_str)
                    .map(SmolStr::new)
                    .or_else(|| defaults_properties.valuetext.clone()),
            ),
            SemanticProperty::ErrorMessage => update(
                &mut node.properties_mut().error_message,
                match value {
                    None | Some(UiValue::Null) => defaults_properties.error_message,
                    Some(value) => links.and_then(|links| links.resolve_relation(tree, id, value)),
                },
            ),
            SemanticProperty::Required => update(
                &mut node.properties_mut().required,
                value
                    .and_then(UiValue::as_bool)
                    .or(defaults_properties.required),
            ),
            SemanticProperty::Busy => update(
                &mut node.properties_mut().busy,
                value
                    .and_then(UiValue::as_bool)
                    .or(defaults_properties.busy),
            ),
            SemanticProperty::Sort => update(
                &mut node.properties_mut().sort_direction,
                match value.and_then(UiValue::as_str) {
                    Some("none") => Some(SortDirection::None),
                    Some("ascending") => Some(SortDirection::Ascending),
                    Some("descending") => Some(SortDirection::Descending),
                    Some("other") => Some(SortDirection::Other),
                    _ => defaults_properties.sort_direction,
                },
            ),
            SemanticProperty::KeyShortcuts => update(
                &mut node.properties_mut().keyshortcuts,
                value
                    .and_then(UiValue::as_str)
                    .map(SmolStr::new)
                    .or_else(|| defaults_properties.keyshortcuts.clone()),
            ),
            SemanticProperty::Current => update(
                &mut node.properties_mut().current,
                value.and_then(current).or(defaults_properties.current),
            ),
        };
        semantics_changed += usize::from(changed);
    }
    if semantics_changed != 0 {
        node.properties = node.properties.filter(|props| **props != empty_properties);
        let _ = tree
            .node_mut(id)
            .and_then(|mut target| target.set_semantics(Some(node)));
    }
    patched + semantics_changed
}

fn current(value: &UiValue) -> Option<AriaCurrent> {
    Some(match (value.as_bool(), value.as_str()) {
        (Some(false), _) | (_, Some("false")) => AriaCurrent::False,
        (Some(true), _) | (_, Some("true")) => AriaCurrent::True,
        (_, Some("page")) => AriaCurrent::Page,
        (_, Some("step")) => AriaCurrent::Step,
        (_, Some("location")) => AriaCurrent::Location,
        (_, Some("date")) => AriaCurrent::Date,
        (_, Some("time")) => AriaCurrent::Time,
        _ => return None,
    })
}

fn update<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        return false;
    }
    *slot = value;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{NodeKind, NodeStyle, RemovalLagged};

    #[test]
    fn inserting_a_scope_does_not_rebind_retained_row_visuals() {
        let mut tree = UiTree::new();
        let [source, part, inserted] =
            [(); 3].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
        let name = SmolStr::new_static("source");
        let mut links = LinkIndex::default();
        let mut changes = MountChanges::default();
        links.register(&mut tree, 1, source, Some(&name), false, None);
        links.register(
            &mut tree,
            1,
            part,
            None,
            true,
            VisualLink::parse("#source selected"),
        );
        links.finish(&mut tree, &mut changes);
        let row_scope = links.members[part].scope;
        tree.set_pseudo_state(source, fret_core::PseudoState::SELECTED, true);
        assert_eq!(tree.state_attr(part, "data-visual-selected"), Some("true"));

        links.begin_rebuild(None, &mut changes);
        links.register(&mut tree, 1, inserted, Some(&name), false, None);
        links.register(&mut tree, 2, source, Some(&name), false, None);
        links.register(
            &mut tree,
            2,
            part,
            None,
            true,
            VisualLink::parse("#source selected"),
        );
        assert_eq!(links.members[part].scope, row_scope);
        assert_eq!(
            links.dirty,
            FxHashSet::from_iter([links.members[inserted].scope])
        );
        links.finish(&mut tree, &mut changes);
        assert_eq!(tree.state_attr(part, "data-visual-selected"), Some("true"));
    }

    #[test]
    fn link_scope_removals_prune_readers_and_targets_in_both_paths() {
        for overflow in [false, true] {
            let mut tree = UiTree::new();
            let [old_source, source, old_target, target, retired_scope] =
                [(); 5].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
            let name = SmolStr::new_static("label");
            let retired_name = SmolStr::new_static("obsolete");
            let mut links = LinkIndex::default();
            links.register(&mut tree, 0, old_source, Some(&retired_name), true, None);
            links.register(&mut tree, 0, source, None, true, None);
            links.register(&mut tree, 0, old_target, Some(&name), false, None);
            links.register(&mut tree, 0, target, Some(&name), false, None);
            links.register(&mut tree, 1, retired_scope, None, true, None);
            let mut changes = MountChanges::default();
            links.finish(&mut tree, &mut changes);
            let mut probe = tree.removal_cursor();
            assert_eq!(links.resolve(&tree, source, Some(&"#label".into())), None);
            assert!(tree.remove_subtree(old_source));
            assert!(tree.remove_subtree(old_target));
            assert!(tree.remove_subtree(retired_scope));
            if overflow {
                for _ in 0..4_100 {
                    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
                    assert!(tree.remove_subtree(node));
                }
                assert!(matches!(
                    tree.drain_removals(&mut probe),
                    Err(RemovalLagged)
                ));
            }
            links.queue_removals(&mut tree, &mut changes);
            assert_eq!(links.members.len(), 2);
            assert_eq!(links.scopes.len(), 1);
            assert_eq!(links.scopes[&0].sources, FxHashSet::from_iter([source]));
            assert_eq!(links.scopes[&0].targets.len(), 1);
            assert_eq!(links.scopes[&0].targets[&name].as_slice(), [target]);
            assert_eq!(
                links.resolve(&tree, source, Some(&"#label".into())),
                Some(target)
            );
        }
    }

    #[test]
    fn finishing_a_rebuild_keeps_the_unread_cursor() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut links = LinkIndex::default();
        let mut changes = MountChanges::default();
        links.finish(&mut tree, &mut changes);
        assert!(tree.remove_subtree(node));
        links.begin_rebuild(None, &mut changes);
        links.finish(&mut tree, &mut changes);
        assert!(
            tree.drain_removals(links.removals.as_mut().unwrap())
                .unwrap()
                .eq([node])
        );
    }
}
