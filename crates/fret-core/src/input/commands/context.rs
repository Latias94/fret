use std::sync::{Arc, Weak};

use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{CommandRegistry, ContextTag, KeyContextId, SeatId, SurfaceOrigin};
use crate::{
    NodeId, OccupantEpoch, OccupantId, TreeId, UiTree, UiValue, behaviors::Interaction,
    tree::next_identity,
};

/// Name used to resolve a command-context slot along the captured route.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContextKey(pub SmolStr);

impl<Str: Into<SmolStr>> From<Str> for ContextKey {
    fn from(key: Str) -> Self {
        Self(key.into())
    }
}

/// Value or explicit shadowing instruction registered for a context key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ContextSlotValue {
    /// Binds a value, including an explicit [`UiValue::Null`].
    Value(UiValue),
    /// Blocks lookup of the key in more distant scopes and fallback layers.
    Mask,
}

/// Outcome of reading a key from a captured command context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextLookup<Value> {
    /// A value resolved, and a typed projection succeeded if requested.
    Found(Value),
    /// No route slot or live fallback supplied this key.
    Missing,
    /// The nearest matching slot explicitly blocked further lookup.
    Masked,
    /// A value resolved, but the requested typed projection failed.
    TypeMismatch,
}

/// A stable host identity shared by context values that can be used together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContextDomain(pub SmolStr);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum SlotDomain {
    Untagged,
    Scoped(ContextDomain),
    Shared,
}

/// Input route used to capture a command context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CommandRoute {
    /// Uses the seat's focused route or its default target.
    #[default]
    Focus,
    /// Uses the current pointer hover route.
    Hover,
}

/// Opaque identifier for a fallback layer installed on a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackLayerId(u64);

/// Provenance of the resolved slot value or mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextOrigin {
    /// A slot supplied by a node along the command route.
    Node {
        /// Presenting tree and surface at capture.
        surface: SurfaceOrigin,
        /// Node that provided the value or mask.
        node: NodeId,
        /// Identity stamp of the captured occupant.
        identity: u64,
    },
    /// A value supplied by a host fallback layer.
    Fallback {
        /// Installed fallback that provided the value.
        layer: FallbackLayerId,
        /// Host-supplied origin, when the fallback was bound to a surface.
        surface: Option<SurfaceOrigin>,
    },
}

/// Host-authorized values for keys that are absent from the command route.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextFallback {
    values: SmallVec<[(ContextKey, UiValue); 2]>,
    domain: SlotDomain,
    origin: Option<SurfaceOrigin>,
    owner: Option<ContextOwner>,
}

impl ContextFallback {
    /// Creates an untagged fallback without a surface origin or lifetime owner.
    pub fn new<Key: Into<ContextKey>>(values: impl IntoIterator<Item = (Key, UiValue)>) -> Self {
        Self {
            values: values
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
            domain: SlotDomain::Untagged,
            origin: None,
            owner: None,
        }
    }

    /// Restricts the supplied values to the named command domain.
    pub fn with_domain(mut self, domain: ContextDomain) -> Self {
        self.domain = SlotDomain::Scoped(domain);
        self
    }

    /// Marks workspace-wide values as compatible with any command domain.
    pub fn shared(mut self) -> Self {
        self.domain = SlotDomain::Shared;
        self
    }

    /// Stamps the values with a source surface. Foreign origins also require a live owner.
    pub fn with_origin(mut self, origin: SurfaceOrigin) -> Self {
        self.origin = Some(origin);
        self
    }

    /// Revokes this layer when the last strong reference to its host lifetime is dropped.
    pub fn with_owner(mut self, owner: Weak<()>) -> Self {
        self.owner = Some(ContextOwner(owner));
        self
    }
}

#[derive(Debug, Clone)]
struct ContextOwner(Weak<()>);

impl PartialEq for ContextOwner {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl ContextOwner {
    fn is_live(owner: Option<&Self>) -> bool {
        owner.is_none_or(|owner| owner.0.strong_count() != 0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct InstalledFallback {
    id: FallbackLayerId,
    spec: ContextFallback,
    local_origin: Scope,
}

impl InstalledFallback {
    fn is_live(&self, tree: &UiTree) -> bool {
        ContextOwner::is_live(self.spec.owner.as_ref())
            && (self
                .spec
                .origin
                .is_none_or(|origin| origin.tree == tree.id())
                || self.spec.owner.is_some())
            && self
                .local_origin
                .iter()
                .all(|stamp| stamp.scope_is_live(tree))
            && self
                .local_origin
                .first()
                .is_none_or(|stamp| tree.is_available(stamp.node))
    }
}

#[derive(Debug, Clone, PartialEq)]
struct NodeSlot {
    key: ContextKey,
    value: ContextSlotValue,
    owner: Option<ContextOwner>,
}

#[derive(Debug, Default)]
pub(super) struct ContextSlots {
    entries: SmallVec<[NodeSlot; 2]>,
    domain: Option<ContextDomain>,
}

impl ContextSlots {
    fn live_slots(&self) -> impl Iterator<Item = &NodeSlot> {
        self.entries
            .iter()
            .filter(|entry| ContextOwner::is_live(entry.owner.as_ref()))
    }

    fn owned_count(&self) -> usize {
        self.live_slots()
            .filter(|entry| entry.owner.is_some())
            .count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct ScopeStamp {
    node: NodeId,
    parent: Option<NodeId>,
    identity: u64,
    #[serde(default)]
    occupant: Option<OccupantEpoch>,
    lifetime: u64,
    slots_revision: u64,
    owned_slots: usize,
}

#[derive(Debug, Default)]
pub(super) struct ScopeState {
    lifetime: u64,
    slots_revision: u64,
    owner: Option<ContextOwner>,
}

impl ScopeStamp {
    fn capture(tree: &UiTree, node: NodeId) -> Self {
        let registry = tree.commands();
        let scope = registry.scopes.get(node);
        Self {
            node,
            parent: tree.state_parent(node),
            identity: tree.semantics_id(node),
            occupant: tree.occupant_epoch(node),
            lifetime: scope.map_or(0, |scope| scope.lifetime),
            slots_revision: scope.map_or(0, |scope| scope.slots_revision),
            owned_slots: registry
                .context_slots
                .get(node)
                .map_or(0, ContextSlots::owned_count),
        }
    }

    fn is_live(&self, tree: &UiTree) -> bool {
        self.scope_is_live(tree)
            && self.slots_revision
                == tree
                    .commands()
                    .scopes
                    .get(self.node)
                    .map_or(0, |scope| scope.slots_revision)
            && self.owned_slots
                == tree
                    .commands()
                    .context_slots
                    .get(self.node)
                    .map_or(0, ContextSlots::owned_count)
    }

    fn scope_is_live(&self, tree: &UiTree) -> bool {
        let scope = tree.commands().scopes.get(self.node);
        occupant_matches(tree, self.node, self.occupant, self.identity)
            && self.parent == tree.state_parent(self.node)
            && self.lifetime == scope.map_or(0, |scope| scope.lifetime)
            && ContextOwner::is_live(scope.and_then(|scope| scope.owner.as_ref()))
    }
}

fn occupant_matches(
    tree: &UiTree,
    node: NodeId,
    epoch: Option<OccupantEpoch>,
    legacy_id: u64,
) -> bool {
    tree.occupant_epoch(node).is_some_and(|current| {
        epoch.map_or_else(
            || tree.semantics_id(node) == legacy_id,
            |epoch| current == epoch,
        )
    })
}

type Scope = SmallVec<[ScopeStamp; 4]>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ResolvedSlot {
    key: ContextKey,
    value: ContextSlotValue,
    origin: ContextOrigin,
    domain: SlotDomain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct LayerOpening {
    root: NodeId,
    generation: u64,
}

/// An immutable snapshot of one seat's command route and its resolved context slots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandContext {
    tree: TreeId,
    pub(in crate::input) surface: NodeId,
    pub(in crate::input) seat: SeatId,
    focus: Option<(NodeId, u64)>,
    #[serde(default)]
    focus_epoch: Option<OccupantEpoch>,
    #[serde(default)]
    seat_generation: u64,
    pub(in crate::input) target: NodeId,
    route: CommandRoute,
    scope: Scope,
    slots: SmallVec<[ResolvedSlot; 2]>,
    domain: Option<ContextDomain>,
    fallback_revision: u64,
    pub(in crate::input) tags: SmallVec<[ContextTag; 4]>,
    pub(in crate::input) tag_sources: SmallVec<[KeyContextId; 4]>,
    pub(in crate::input) layer: Option<NodeId>,
    #[serde(default)]
    layer_generation: Option<u64>,
    pub(in crate::input) global_shortcuts: bool,
    opener: Option<Arc<CommandContext>>,
    opening: Option<LayerOpening>,
    #[serde(default, skip_serializing_if = "SmallVec::is_empty")]
    source_openings: SmallVec<[LayerOpening; 1]>,
    #[serde(skip)]
    domain_hit: Option<(crate::behaviors::DomainHit, u64)>,
}

impl CommandContext {
    pub(crate) fn set_domain_hit(&mut self, tree: &UiTree, hit: crate::behaviors::DomainHit) {
        self.domain_hit = Some((hit, tree.input_seat_generation(self.seat)));
    }

    /// A domain hit carried by the captured command's opening route.
    pub fn domain_hit(&self) -> Option<&crate::behaviors::DomainHit> {
        self.domain_hit
            .as_ref()
            .map(|(hit, _)| hit)
            .or_else(|| self.opener()?.domain_hit())
    }

    pub(crate) fn for_layer_opening(mut self, root: NodeId, generation: u64) -> Self {
        if let Some(source) = self.opening.replace(LayerOpening { root, generation }) {
            self.source_openings.push(source);
        }
        self
    }

    pub(crate) fn matches_layer_opening(&self, root: NodeId, generation: u64) -> bool {
        self.opening == Some(LayerOpening { root, generation })
    }

    pub(super) fn without_layer_opening(mut self) -> Self {
        self.opening = None;
        self
    }

    /// Returns the presenting surface's node ID in the captured tree.
    pub fn surface(&self) -> NodeId {
        self.surface
    }

    /// Returns the captured surface together with its tree identity.
    pub fn surface_origin(&self) -> SurfaceOrigin {
        SurfaceOrigin {
            tree: self.tree,
            root: self.surface,
        }
    }

    /// Returns the seat for which this route was captured.
    pub fn seat(&self) -> SeatId {
        self.seat
    }

    /// Returns the seat's captured focus target, if any.
    pub fn focus(&self) -> Option<NodeId> {
        self.focus.map(|(node, _)| node)
    }

    /// Returns the node from which context resolution began.
    pub fn target(&self) -> NodeId {
        self.target
    }

    pub(crate) fn target_occupant(&self, tree: &UiTree) -> Option<OccupantId> {
        let stamp = self
            .scope
            .first()
            .filter(|stamp| stamp.node == self.target)?;
        (self.tree == tree.id()
            && occupant_matches(tree, stamp.node, stamp.occupant, stamp.identity))
        .then(|| tree.occupant_id(stamp.node))
        .flatten()
    }

    /// Returns whether the command captured its focus or hover route.
    pub fn route(&self) -> CommandRoute {
        self.route
    }

    /// Borrows the context inherited from an overlay's opening, if present.
    pub fn opener(&self) -> Option<&Self> {
        self.opener.as_deref()
    }

    /// Returns the resolved value of the canonical `entity` slot, if present.
    pub fn entity(&self) -> Option<&UiValue> {
        match self.slot("entity") {
            ContextLookup::Found(value) => Some(value),
            _ => None,
        }
    }

    /// Reads a resolved slot, preserving the distinction between a mask and an absent key.
    pub fn slot(&self, key: &str) -> ContextLookup<&UiValue> {
        match self.resolved_slot(key).map(|slot| &slot.value) {
            Some(ContextSlotValue::Value(value)) => ContextLookup::Found(value),
            Some(ContextSlotValue::Mask) => ContextLookup::Masked,
            None => ContextLookup::Missing,
        }
    }

    /// Projects a resolved value to a caller-supplied type. `None` from `project`
    /// produces [`ContextLookup::TypeMismatch`].
    pub fn slot_typed<'context, Value>(
        &'context self,
        key: &str,
        project: impl FnOnce(&'context UiValue) -> Option<Value>,
    ) -> ContextLookup<Value> {
        match self.slot(key) {
            ContextLookup::Found(value) => {
                project(value).map_or(ContextLookup::TypeMismatch, ContextLookup::Found)
            }
            ContextLookup::Masked => ContextLookup::Masked,
            ContextLookup::Missing => ContextLookup::Missing,
            ContextLookup::TypeMismatch => ContextLookup::TypeMismatch,
        }
    }

    /// Returns where the captured value or mask for `key` came from.
    pub fn slot_origin(&self, key: &str) -> Option<ContextOrigin> {
        self.resolved_slot(key).map(|slot| slot.origin)
    }

    /// Returns a scoped slot's domain. Shared, untagged, and absent slots return `None`.
    pub fn slot_domain(&self, key: &str) -> Option<&ContextDomain> {
        match &self.resolved_slot(key)?.domain {
            SlotDomain::Scoped(domain) => Some(domain),
            SlotDomain::Untagged | SlotDomain::Shared => None,
        }
    }

    /// The pinned domain, or the domain of the resolved, unmasked context values.
    pub fn domain(&self) -> Option<&ContextDomain> {
        self.domain.as_ref().or_else(|| {
            self.slots
                .iter()
                .find_map(|slot| match (&slot.value, &slot.domain) {
                    (ContextSlotValue::Value(_), SlotDomain::Scoped(domain)) => Some(domain),
                    _ => None,
                })
        })
    }

    fn resolved_slot(&self, key: &str) -> Option<&ResolvedSlot> {
        self.slots.iter().find(|slot| slot.key.0 == key)
    }

    /// Tags of the target and its opening route, nearest first.
    pub fn tags(&self) -> &[ContextTag] {
        &self.tags
    }

    /// Checks snapshot identity, context domains, and host authorization.
    pub fn is_valid_in(&self, tree: &UiTree) -> bool {
        tree.validate_command_context(self).is_ok()
    }

    pub(super) fn is_live(&self, tree: &UiTree) -> bool {
        self.tree == tree.id()
            && self.seat_generation == tree.input_seat_generation(self.seat)
            && self.fallback_revision == tree.commands().fallback_revision
            && tree.is_available(self.surface)
            && tree.is_available(self.target)
            && tree.interaction_mount_live(self.target)
            && self.focus.is_none_or(|(node, identity)| {
                occupant_matches(tree, node, self.focus_epoch, identity)
            })
            && (self.route != CommandRoute::Hover
                || (tree.eligibility(self.target).is_pointer_hittable()
                    && tree
                        .ancestors(self.target)
                        .all(|node| tree.eligibility(node).allows(Interaction::Pointer))))
            && self
                .scope
                .first()
                .is_some_and(|stamp| stamp.node == self.target)
            && self.scope.iter().all(|stamp| stamp.is_live(tree))
            && tree
                .routed_layer_scope(self.surface, self.target)
                .map(|scope| scope.node)
                == self.layer
            && self.layer.is_none_or(|layer| {
                !tree.layers().is_unprojectable_non_modal(layer)
                    && self.layer_generation.is_none_or(|generation| {
                        tree.layer_open_generation(layer) == Some(generation)
                    })
                    && tree.layer_opener_is_live(layer)
                    && tree
                        .portal_domain_hit(layer)
                        .is_none_or(|hit| self.opener().and_then(Self::domain_hit) == Some(hit))
            })
            && self
                .opening
                .iter()
                .chain(&self.source_openings)
                .all(|opening| {
                    tree.layer_open_generation(opening.root) == Some(opening.generation)
                        && !tree.layers().is_unprojectable_non_modal(opening.root)
                        && tree
                            .portal_domain_hit(opening.root)
                            .is_none_or(|hit| self.domain_hit() == Some(hit))
                })
            && self.domain_hit.as_ref().is_none_or(|(hit, generation)| {
                *generation == tree.input_seat_generation(self.seat) && hit.is_live(tree)
            })
            && self.tags.len() == self.tag_sources.len()
            && self
                .tags
                .iter()
                .zip(&self.tag_sources)
                .all(|(tag, &source)| tree.keymap().context_is_live(source, tag))
            && self.slots.iter().all(|slot| match slot.origin {
                ContextOrigin::Node { .. } => true,
                ContextOrigin::Fallback { layer, .. } => tree
                    .commands()
                    .fallbacks
                    .iter()
                    .any(|installed| installed.id == layer && installed.is_live(tree)),
            })
            && self
                .opener
                .as_ref()
                .is_none_or(|context| context.is_live(tree))
    }

    pub(super) fn domains_match(&self) -> bool {
        let mut domains = self
            .domain
            .iter()
            .map(Some)
            .chain(
                self.slots
                    .iter()
                    .filter_map(|slot| match (&slot.value, &slot.domain) {
                        (ContextSlotValue::Mask, _) | (_, SlotDomain::Shared) => None,
                        (_, SlotDomain::Scoped(domain)) => Some(Some(domain)),
                        (_, SlotDomain::Untagged) => Some(None),
                    }),
            );
        domains
            .next()
            .is_none_or(|first| domains.all(|domain| domain == first))
    }
}

impl CommandRegistry {
    pub(in crate::input) fn retire_context_node(&mut self, node: NodeId) {
        self.context_slots.remove(node);
        self.scopes.remove(node);
    }
}

impl UiTree {
    pub(crate) fn command_scope_owner(&self, node: NodeId) -> Option<NodeId> {
        std::iter::successors(Some(node), |&node| self.parent(node)).find(|&node| {
            self.commands()
                .scopes
                .get(node)
                .is_some_and(|scope| scope.owner.is_some())
        })
    }

    pub(crate) fn invalidate_command_scope(&mut self, node: NodeId) {
        if self.kind(node).is_some() {
            self.input
                .keymap
                .commands
                .scopes
                .entry(node)
                .expect("live node")
                .or_default()
                .lifetime = next_identity();
        }
    }

    /// Associates a mount root with the lifetime of its owning blueprint.
    pub fn set_command_scope_owner(&mut self, root: NodeId, owner: Weak<()>) {
        if self.kind(root).is_none() {
            return;
        }
        let scope = self
            .input
            .keymap
            .commands
            .scopes
            .entry(root)
            .expect("live node")
            .or_default();
        let owner = Some(ContextOwner(owner));
        if scope.owner != owner {
            scope.lifetime = next_identity();
            scope.owner = owner;
            self.prune_key_chord();
        }
    }

    /// Sets a host-owned slot on a live node. `None` removes the slot and lets lookup
    /// continue along the route or into fallbacks.
    pub fn set_command_context_slot(
        &mut self,
        node: NodeId,
        key: impl Into<ContextKey>,
        value: Option<ContextSlotValue>,
    ) {
        if self.kind(node).is_none() {
            return;
        }
        let key = key.into();
        let slots = &mut self.input.keymap.commands.context_slots;
        if let Some(value) = value {
            let entries = &mut slots.entry(node).expect("live node").or_default().entries;
            let next = NodeSlot {
                key,
                value,
                owner: None,
            };
            if let Some(current) = entries.iter_mut().find(|slot| slot.key == next.key) {
                if *current == next {
                    return;
                }
                *current = next;
            } else {
                entries.push(next);
            }
        } else if let Some(slots) = slots.get_mut(node) {
            let Some(index) = slots.entries.iter().position(|slot| slot.key == key) else {
                return;
            };
            slots.entries.remove(index);
        } else {
            return;
        }
        self.command_slots_changed(node);
    }

    /// Installs an explicit mask that stops lookup of `key` beyond this node.
    pub fn mask_command_context_slot(&mut self, node: NodeId, key: impl Into<ContextKey>) {
        self.set_command_context_slot(node, key, Some(ContextSlotValue::Mask));
    }

    /// Clears all context slots on a node and invalidates snapshots depending on them.
    pub fn clear_command_context_slots(&mut self, node: NodeId) {
        if let Some(slots) = self.input.keymap.commands.context_slots.get_mut(node)
            && !slots.entries.is_empty()
        {
            slots.entries.clear();
            self.command_slots_changed(node);
        }
    }

    /// Replaces the slots supplied by an authored mount. Host-set slots take precedence here.
    pub fn set_owned_command_context_slots(
        &mut self,
        node: NodeId,
        values: impl IntoIterator<Item = (ContextKey, ContextSlotValue)>,
        owner: Weak<()>,
    ) {
        if self.kind(node).is_none() || owner.strong_count() == 0 {
            return;
        }
        let owner = Some(ContextOwner(owner));
        let mut values = values.into_iter().peekable();
        let slots = &mut self.input.keymap.commands.context_slots;
        if values.peek().is_none()
            && !slots
                .get(node)
                .is_some_and(|slots| slots.entries.iter().any(|slot| slot.owner == owner))
        {
            return;
        }
        let entries = &mut slots.entry(node).expect("live node").or_default().entries;
        let mut next: SmallVec<[NodeSlot; 2]> = entries
            .iter()
            .filter(|entry| entry.owner != owner && ContextOwner::is_live(entry.owner.as_ref()))
            .cloned()
            .collect();
        for (key, value) in values {
            if !next.iter().any(|slot| slot.key == key) {
                next.push(NodeSlot {
                    key,
                    value,
                    owner: owner.clone(),
                });
            }
        }
        if *entries != next {
            *entries = next;
            self.command_slots_changed(node);
        }
    }

    /// Pins a route, and the slots provided by its subtree, to a host domain.
    pub fn set_command_context_domain(&mut self, node: NodeId, domain: Option<ContextDomain>) {
        if self.kind(node).is_none() {
            return;
        }
        let slots = &mut self.input.keymap.commands.context_slots;
        if slots.get(node).and_then(|slots| slots.domain.as_ref()) != domain.as_ref() {
            slots.entry(node).expect("live node").or_default().domain = domain;
            self.sync_key_context_scope(node);
            self.command_slots_changed(node);
        }
    }

    pub(in crate::input) fn command_context_has_domain(&self, node: NodeId) -> bool {
        self.commands()
            .context_slots
            .get(node)
            .is_some_and(|slots| slots.domain.is_some())
    }

    fn command_slots_changed(&mut self, node: NodeId) {
        let slots = &mut self.input.keymap.commands.context_slots;
        if slots
            .get(node)
            .is_some_and(|slots| slots.entries.is_empty() && slots.domain.is_none())
        {
            slots.remove(node);
        }
        self.input
            .keymap
            .commands
            .scopes
            .entry(node)
            .expect("live node")
            .or_default()
            .slots_revision = next_identity();
        self.prune_key_chord();
    }

    /// Associates an entity with the canonical `entity` slot.
    pub fn set_command_entity(&mut self, node: NodeId, entity: Option<UiValue>) {
        self.set_command_context_slot(node, "entity", entity.map(ContextSlotValue::Value));
    }

    /// Appends a fallback layer after the previously declared layers, in descending priority.
    pub fn push_context_fallback(&mut self, fallback: ContextFallback) -> FallbackLayerId {
        let id = FallbackLayerId(next_identity());
        let local_origin = self.fallback_origin_scope(&fallback);
        self.input
            .keymap
            .commands
            .fallbacks
            .push(InstalledFallback {
                id,
                spec: fallback,
                local_origin,
            });
        self.context_fallbacks_changed();
        id
    }

    /// Updates a fallback in place, retaining its priority. Returns `false` for an unknown ID.
    pub fn set_context_fallback(&mut self, id: FallbackLayerId, fallback: ContextFallback) -> bool {
        let local_origin = self.fallback_origin_scope(&fallback);
        let Some(current) = self
            .input
            .keymap
            .commands
            .fallbacks
            .iter_mut()
            .find(|layer| layer.id == id)
        else {
            return false;
        };
        let next = InstalledFallback {
            id,
            spec: fallback,
            local_origin,
        };
        if *current != next {
            *current = next;
            self.context_fallbacks_changed();
        }
        true
    }

    /// Removes a fallback and invalidates dependent snapshots. Returns whether it was installed.
    pub fn remove_context_fallback(&mut self, id: FallbackLayerId) -> bool {
        let layers = &mut self.input.keymap.commands.fallbacks;
        let Some(index) = layers.iter().position(|layer| layer.id == id) else {
            return false;
        };
        layers.remove(index);
        self.context_fallbacks_changed();
        true
    }

    fn context_fallbacks_changed(&mut self) {
        self.input.keymap.commands.fallback_revision += 1;
        self.prune_key_chord();
    }

    fn fallback_origin_scope(&self, fallback: &ContextFallback) -> Scope {
        fallback
            .origin
            .filter(|origin| origin.tree == self.id())
            .map_or_else(Scope::new, |origin| {
                self.surface_ancestors(origin.root)
                    .map(|node| ScopeStamp::capture(self, node))
                    .collect()
            })
    }

    /// Captures an explicit target or the seat's focused route before presenting an overlay.
    pub fn capture_command_context(
        &self,
        surface: NodeId,
        seat: SeatId,
        target: Option<NodeId>,
    ) -> Option<CommandContext> {
        let eligible = |node| self.can_interact_for_seat(surface, seat, node, Interaction::Restore);
        let focus = self.focused_for_seat(seat).filter(|&node| eligible(node));
        let target = target
            .or(focus)
            .or_else(|| self.layer_input_scope(surface))
            .unwrap_or(surface);
        eligible(target).then(|| {
            self.command_context_for_route(surface, seat, focus, target, CommandRoute::Focus)
        })
    }

    pub(in crate::input) fn command_context_for_route(
        &self,
        surface: NodeId,
        seat: SeatId,
        focus: Option<NodeId>,
        target: NodeId,
        route: CommandRoute,
    ) -> CommandContext {
        let mut tags = SmallVec::new();
        let mut tag_sources = SmallVec::new();
        let mut providers = SmallVec::<[NodeId; 8]>::new();
        let layer = self.routed_layer_scope(surface, target);
        for node in self.routed_ancestors(surface, target) {
            if let Some((tag, source)) = self.key_context(node) {
                tags.push(tag.clone());
                tag_sources.push(source);
            }
            if self.commands().context_slots.contains_key(node) {
                providers.push(node);
            }
        }
        let opener = layer
            .and_then(|scope| self.layer_command_context(scope.node, seat))
            .cloned();
        let origin = self.surface_origin(surface);
        let mut slots = SmallVec::new();
        let mut domain = opener.as_ref().and_then(|context| context.domain.as_ref());
        if let Some(opener) = &opener {
            tags.extend(opener.tags.iter().cloned());
            tag_sources.extend_from_slice(&opener.tag_sources);
            slots.clone_from(&opener.slots);
        }
        for node in providers.into_iter().rev() {
            let provider = &self.commands().context_slots[node];
            domain = provider.domain.as_ref().or(domain);
            for entry in provider.live_slots() {
                let next = ResolvedSlot {
                    key: entry.key.clone(),
                    value: entry.value.clone(),
                    origin: ContextOrigin::Node {
                        surface: origin,
                        node,
                        identity: self.semantics_id(node),
                    },
                    domain: domain
                        .cloned()
                        .map_or(SlotDomain::Untagged, SlotDomain::Scoped),
                };
                if let Some(current) = slots.iter_mut().find(|slot| slot.key == next.key) {
                    *current = next;
                } else {
                    slots.push(next);
                }
            }
        }
        for layer in self
            .commands()
            .fallbacks
            .iter()
            .filter(|layer| layer.is_live(self))
        {
            for (key, value) in &layer.spec.values {
                if !slots.iter().any(|slot| slot.key == *key) {
                    slots.push(ResolvedSlot {
                        key: key.clone(),
                        value: ContextSlotValue::Value(value.clone()),
                        origin: ContextOrigin::Fallback {
                            layer: layer.id,
                            surface: layer.spec.origin,
                        },
                        domain: layer.spec.domain.clone(),
                    });
                }
            }
        }
        let mut scope: Scope = self
            .surface_ancestors(target)
            .map(|node| ScopeStamp::capture(self, node))
            .collect();
        if let Some(layer) = layer {
            for node in std::iter::successors(self.parent(layer.node), |&node| self.parent(node)) {
                if self
                    .commands()
                    .scopes
                    .get(node)
                    .is_some_and(|scope| scope.owner.is_some())
                    && !scope.iter().any(|stamp| stamp.node == node)
                {
                    scope.push(ScopeStamp::capture(self, node));
                }
            }
        }
        CommandContext {
            tree: self.id(),
            surface,
            seat,
            seat_generation: self.input_seat_generation(seat),
            target,
            route,
            scope,
            slots,
            domain: domain.cloned(),
            fallback_revision: self.commands().fallback_revision,
            tags,
            tag_sources,
            layer: layer.map(|scope| scope.node),
            layer_generation: layer.map(|scope| scope.opening_generation),
            opener,
            opening: None,
            source_openings: SmallVec::new(),
            domain_hit: None,
            focus: focus.map(|focus| (focus, self.semantics_id(focus))),
            focus_epoch: focus.and_then(|focus| self.occupant_epoch(focus)),
            global_shortcuts: self.global_shortcuts_allowed(surface, Some(target)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FocusMode, NodeKind, NodeStyle};

    #[test]
    fn retiring_either_the_target_or_captured_focus_invalidates_the_context() {
        for retire_focus in [false, true] {
            let mut tree = UiTree::new();
            let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
            let style = NodeStyle::default().with(|style| style.focus_mode = FocusMode::All);
            let focus = tree.spawn_child(surface, NodeKind::Box, style).unwrap();
            let target = tree
                .spawn_child(surface, NodeKind::Box, NodeStyle::default())
                .unwrap();
            assert!(tree.set_focus_in(surface, focus));
            let capture = |tree: &UiTree| {
                tree.capture_command_context(surface, SeatId::PRIMARY, Some(target))
                    .unwrap()
            };
            let context = capture(&tree);
            assert_eq!(context.target(), target);
            assert_eq!(context.focus(), Some(focus));
            assert!(context.is_valid_in(&tree));

            let retired = if retire_focus { focus } else { target };
            let old = tree.occupant_id(retired).unwrap();
            assert_ne!(tree.retire_occupant(retired), Some(old.epoch));
            assert_eq!(tree.parent(retired), Some(surface));
            assert!(!context.is_valid_in(&tree));
            assert!(capture(&tree).is_valid_in(&tree));
        }
    }
}
