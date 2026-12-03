use std::cell::LazyCell;

use fret_core::{
    NodeId, RemovalCursor, UiTree,
    semantics::{
        AriaCurrent, LiveRegion, Orientation, SemanticsFlags, SemanticsNode, SemanticsNumeric,
        SemanticsProperties, SemanticsRole, SortDirection,
    },
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{configuration::configuration_link, reconcile::MountChanges};
use crate::value::UiValue;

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
    sources: Vec<NodeId>,
}

impl LinkScope {
    fn prune(&mut self, members: &SparseSecondaryMap<NodeId, usize>) -> bool {
        self.sources.retain(|&id| members.contains_key(id));
        self.targets.retain(|_, ids| {
            ids.retain(|id| members.contains_key(*id));
            !ids.is_empty()
        });
        !self.sources.is_empty() || !self.targets.is_empty()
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
            for field in SemanticProperty::RELATIONS {
                if changes.prop(id, field.name()).is_some() {
                    changes.mark_semantics(id, field);
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct LinkIndex {
    scopes: FxHashMap<usize, LinkScope>,
    members: SparseSecondaryMap<NodeId, usize>,
    removals: Option<RemovalCursor>,
}

impl LinkIndex {
    pub(super) fn begin_rebuild(&mut self) {
        self.scopes.clear();
        self.members.clear();
    }

    pub(super) fn register(
        &mut self,
        scope: usize,
        id: NodeId,
        name: Option<&SmolStr>,
        source: bool,
    ) {
        if name.is_none() && !source {
            return;
        }
        self.members.insert(id, scope);
        let scope = self.scopes.entry(scope).or_default();
        if let Some(name) = name {
            scope.targets.entry(name.clone()).or_default().push(id);
        }
        if source {
            scope.sources.push(id);
        }
    }

    pub(super) fn finish(&mut self, tree: &UiTree, changes: &mut MountChanges) {
        self.removals.get_or_insert_with(|| tree.removal_cursor());
        for scope in self.scopes.values() {
            scope.queue(changes);
        }
    }

    pub(super) fn queue_removals(&mut self, tree: &UiTree, changes: &mut MountChanges) {
        let Some(cursor) = &mut self.removals else {
            return;
        };
        match tree.drain_removals(cursor) {
            Ok(removed) => {
                let affected: FxHashSet<_> =
                    removed.filter_map(|id| self.members.remove(id)).collect();
                for scope in affected {
                    let links = self.scopes.get_mut(&scope).expect("registered link scope");
                    if links.prune(&self.members) {
                        links.queue(changes);
                    } else {
                        self.scopes.remove(&scope);
                    }
                }
            }
            Err(_) => {
                self.members.retain(|id, _| tree.kind(id).is_some());
                self.scopes.retain(|_, scope| {
                    let live = scope.prune(&self.members);
                    scope.queue(changes);
                    live
                });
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

    pub(super) fn resolve_where(
        &self,
        tree: &UiTree,
        id: NodeId,
        value: Option<&UiValue>,
        in_scope: impl Fn(NodeId) -> bool,
    ) -> Option<NodeId> {
        let name = value?.as_str()?.strip_prefix('#')?;
        let scope = self.scopes.get(self.members.get(id)?)?;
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
                let relation = if matches!(value, None | Some(UiValue::Null)) {
                    if labelled {
                        defaults.labelled_by
                    } else {
                        defaults.described_by
                    }
                } else {
                    links.and_then(|links| links.resolve(tree, id, value))
                };
                let slot = if labelled {
                    &mut node.labelled_by
                } else {
                    &mut node.described_by
                };
                update(slot, relation)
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
                    _ => links.and_then(|links| links.resolve(tree, id, value)),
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
    fn link_scope_removals_prune_readers_and_targets_in_both_paths() {
        for overflow in [false, true] {
            let mut tree = UiTree::new();
            let [old_source, source, old_target, target, retired_scope] =
                [(); 5].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
            let name = SmolStr::new_static("label");
            let retired_name = SmolStr::new_static("obsolete");
            let mut links = LinkIndex::default();
            links.register(0, old_source, Some(&retired_name), true);
            links.register(0, source, None, true);
            links.register(0, old_target, Some(&name), false);
            links.register(0, target, Some(&name), false);
            links.register(1, retired_scope, None, true);
            let mut changes = MountChanges::default();
            links.finish(&tree, &mut changes);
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
            links.queue_removals(&tree, &mut changes);
            assert_eq!(links.members.len(), 2);
            assert_eq!(links.scopes.len(), 1);
            assert_eq!(links.scopes[&0].sources, [source]);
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
        links.finish(&tree, &mut changes);
        assert!(tree.remove_subtree(node));
        links.begin_rebuild();
        links.finish(&tree, &mut changes);
        assert!(
            tree.drain_removals(links.removals.as_mut().unwrap())
                .unwrap()
                .eq([node])
        );
    }
}
