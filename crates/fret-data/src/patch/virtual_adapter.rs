use std::{
    hash::{Hash, Hasher},
    ops::Range,
    sync::{Arc, Mutex, PoisonError, Weak},
};

use fret_core::{NodeId, OccupantId};
use rustc_hash::FxHashMap;
use smol_str::SmolStr;
use thiserror::Error;

use super::{CompiledModule, Template, is_flow};
use crate::blueprint::{
    BlueprintNode as Node, Parsed, PropExpr, SourceSpan as Span, SpanCheck, invalid,
};
use crate::sandbox::{Checked, SandboxLimit, SandboxLimits};
use crate::schema::{AdapterDescriptor, AdapterTopology};
use crate::{UiValue, ValueKey, ValueKind};

pub(super) mod geometry;
pub(super) mod window;
pub use super::row_pool::VirtualFieldSource;
pub(super) use window::WindowBudget;
pub use window::{
    VirtualAxis, VirtualCell, VirtualItemKey, VirtualRegion, VirtualRevision, VirtualWindowItem,
    VirtualWindowSnapshot,
};

use super::row_pool::VirtualWriteTargets;

/// The size model supplied by a virtual adapter, in logical pixels.
#[derive(Debug, Clone)]
pub enum VirtualRowSize {
    /// A fixed size shared by all rows.
    Fixed(f32),
    /// Resolved size for each row in order.
    Measured(Arc<[f32]>),
}

#[derive(Debug, Error)]
/// A windowed collection snapshot or update failed validation.
#[non_exhaustive]
pub enum VirtualAdapterError {
    #[error("invalid virtual adapter window or row size")]
    /// The visible or pinned range falls outside the logical extent.
    InvalidWindow,
    #[error("virtual adapter keys must be unique nonempty strings or integers")]
    /// A stable key is invalid or repeats in the supplied window.
    InvalidKey,
    #[error("virtual adapter generation or revision is stale")]
    /// The snapshot would regress the provider generation or revision.
    StaleRevision,
    #[error("virtual window exceeds capacity")]
    /// The snapshot exceeds its admitted occupant budget.
    Capacity,
    #[error(
        "two-dimensional virtual adapter snapshots require row and column axes matching the descriptor"
    )]
    /// The snapshot axes do not match the configured dimensions.
    Dimensions,
    #[error("virtual snapshot is missing an admitted row or cell")]
    /// A required visible, pinned, or sticky item has no value.
    MissingItem,
    #[error("invalid virtual grid geometry or missing admitted track offset")]
    /// A size or offset is outside the supported geometry domain.
    InvalidGeometry,
    #[error("invalid or ambiguous virtual row write source")]
    /// A field source does not identify an admitted writable target.
    InvalidWriteSource,
}

/// Identifies one logical occupant of a retained virtual row root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VirtualRowLease(pub(super) OccupantId);

impl VirtualRowLease {
    /// Returns the credential issued by Core for the row root.
    pub fn occupant(self) -> OccupantId {
        self.0
    }
}

/// A persisted or deferred request for a business key in one provider lifetime.
#[derive(Debug, Clone)]
pub struct VirtualKeyLease {
    generation: u64,
    key: VirtualItemKey,
    proof: Arc<()>,
}

impl VirtualKeyLease {
    /// Returns the generation of the provider that issued this handle.
    pub fn provider_generation(&self) -> u64 {
        self.generation
    }

    /// Returns the stable item identity recorded by the handle.
    pub fn key(&self) -> &VirtualItemKey {
        &self.key
    }

    fn matches(&self, generation: u64, proof: &Weak<()>) -> bool {
        self.generation == generation && proof.as_ptr() == Arc::as_ptr(&self.proof)
    }
}

/// An immutable revision of an adapter's rows, global key index, and visible window.
#[derive(Debug, Clone)]
pub struct VirtualAdapterSnapshot {
    generation: u64,
    revision: u64,
    data: SnapshotData,
}

#[derive(Debug, Clone)]
enum SnapshotData {
    Eager(Arc<EagerSnapshot>),
    Window(VirtualWindowSnapshot),
}

#[derive(Debug)]
struct EagerSnapshot {
    rows: Arc<[(ValueKey, UiValue)]>,
    lookup: FxHashMap<ValueKey, usize>,
    visible: Range<usize>,
    sizes: VirtualRowSize,
    offsets: Box<[f32]>,
}

impl VirtualAdapterSnapshot {
    pub(crate) fn same_admitted_snapshot(&self, other: &Self) -> bool {
        self.generation == other.generation
            && self.revision == other.revision
            && match (&self.data, &other.data) {
                (SnapshotData::Eager(old), SnapshotData::Eager(next)) => Arc::ptr_eq(old, next),
                (SnapshotData::Window(old), SnapshotData::Window(next)) => {
                    old.same_admitted_window(next)
                }
                _ => false,
            }
    }

    /// Creates a snapshot over a complete one-dimensional row sequence.
    pub fn new(
        generation: u64,
        revision: u64,
        rows: Vec<(ValueKey, UiValue)>,
        visible: Range<usize>,
        sizes: VirtualRowSize,
    ) -> Result<Self, VirtualAdapterError> {
        if generation == 0 {
            return Err(VirtualAdapterError::StaleRevision);
        }
        let valid_size = |size: f32| size.is_finite() && size > 0.0;
        let valid_sizes = match &sizes {
            VirtualRowSize::Fixed(size) => valid_size(*size),
            VirtualRowSize::Measured(sizes) => {
                sizes.len() == rows.len() && sizes.iter().copied().all(valid_size)
            }
        };
        if visible.start > visible.end || visible.end > rows.len() || !valid_sizes {
            return Err(VirtualAdapterError::InvalidWindow);
        }
        let offsets = match &sizes {
            VirtualRowSize::Fixed(_) => Box::default(),
            VirtualRowSize::Measured(sizes) => {
                let mut offsets = Vec::with_capacity(sizes.len() + 1);
                let mut total = 0.0;
                offsets.push(total);
                for size in sizes.iter().copied() {
                    total += size;
                    offsets.push(total);
                }
                offsets.into_boxed_slice()
            }
        };
        let mut lookup = FxHashMap::with_capacity_and_hasher(rows.len(), Default::default());
        for (index, (key, _)) in rows.iter().enumerate() {
            if !stable_key(key) || lookup.insert(key.clone(), index).is_some() {
                return Err(VirtualAdapterError::InvalidKey);
            }
        }
        Ok(Self {
            generation,
            revision,
            data: SnapshotData::Eager(Arc::new(EagerSnapshot {
                rows: rows.into(),
                lookup,
                visible,
                sizes,
                offsets,
            })),
        })
    }

    /// Returns the provider generation pinned by the snapshot.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the data revision pinned by the snapshot.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns the full logical row count, including rows outside the window.
    pub fn row_count(&self) -> usize {
        match &self.data {
            SnapshotData::Eager(data) => data.rows.len(),
            SnapshotData::Window(data) => data.axis(VirtualAxis::Row).map_or(0, |axis| axis.count),
        }
    }

    /// Returns a borrowed key from an eager snapshot. Window snapshots expose a fallible oracle.
    pub fn key_at(&self, index: usize) -> Option<&ValueKey> {
        let SnapshotData::Eager(data) = &self.data else {
            return None;
        };
        Some(&data.rows.get(index)?.0)
    }

    /// Looks up an eager key. Use `as_window().index_of(...)` for the revisioned oracle.
    pub fn lookup(&self, key: &ValueKey) -> Option<usize> {
        let SnapshotData::Eager(data) = &self.data else {
            return None;
        };
        data.lookup.get(key).copied()
    }

    /// Returns the supplied value at a logical row index, if available.
    pub fn row_at(&self, index: usize) -> Option<&UiValue> {
        match &self.data {
            SnapshotData::Eager(data) => Some(&data.rows.get(index)?.1),
            SnapshotData::Window(data) => Some(&data.item(index, None)?.value),
        }
    }

    /// Returns the logical height at a row index, if known.
    pub fn row_size(&self, index: usize) -> Option<f32> {
        let SnapshotData::Eager(data) = &self.data else {
            return self.as_window()?.axis(VirtualAxis::Row)?.size_at(index);
        };
        data.rows.get(index)?;
        match &data.sizes {
            VirtualRowSize::Fixed(size) => Some(*size),
            VirtualRowSize::Measured(sizes) => sizes.get(index).copied(),
        }
    }

    /// Returns the visible row indices.
    pub fn visible(&self) -> Range<usize> {
        match &self.data {
            SnapshotData::Eager(data) => data.visible.clone(),
            SnapshotData::Window(data) => data
                .axis(VirtualAxis::Row)
                .map_or(0..0, |axis| axis.visible.clone()),
        }
    }

    /// Returns the windowed snapshot when this adapter uses sparse data.
    pub fn as_window(&self) -> Option<&VirtualWindowSnapshot> {
        match &self.data {
            SnapshotData::Window(snapshot) => Some(snapshot),
            SnapshotData::Eager(_) => None,
        }
    }

    fn item_indices(
        &self,
        key: &VirtualItemKey,
    ) -> Result<Option<(usize, Option<usize>)>, VirtualAdapterError> {
        match &self.data {
            SnapshotData::Window(snapshot) => snapshot.item_indices(key),
            SnapshotData::Eager(data) => match key {
                VirtualItemKey::Row(key) if stable_key(key) => {
                    Ok(data.lookup.get(key).map(|&row| (row, None)))
                }
                VirtualItemKey::Row(_) => Err(VirtualAdapterError::InvalidKey),
                VirtualItemKey::Cell { .. } => Err(VirtualAdapterError::Dimensions),
            },
        }
    }
}

impl From<VirtualWindowSnapshot> for VirtualAdapterSnapshot {
    fn from(snapshot: VirtualWindowSnapshot) -> Self {
        let version = snapshot.revision();
        Self {
            generation: version.generation,
            revision: version.revision,
            data: SnapshotData::Window(snapshot),
        }
    }
}

fn stable_key(key: &ValueKey) -> bool {
    match key {
        ValueKey::I64(_) | ValueKey::U64(_) => true,
        ValueKey::Str(value) => !value.is_empty(),
        _ => false,
    }
}

/// A mount's host-injected virtual input. Increment the revision when either the data or window
/// changes. A different provider or an attachment after removal uses a new generation.
#[derive(Clone, Debug, Default)]
pub struct VirtualAdapters {
    entries: FxHashMap<SmolStr, AdapterEntry>,
}

#[derive(Clone, Debug)]
struct AdapterEntry {
    revision: VirtualRevision,
    snapshot: Option<VirtualAdapterSnapshot>,
    // Clones of one unpublished/published revision share its registrations. An insert
    // forks the map, so rejecting an update cannot revoke credentials on the live revision.
    leases: Arc<Mutex<FxHashMap<VirtualItemKey, Weak<()>>>>,
}

impl VirtualAdapters {
    /// Publishes a checked snapshot under the named adapter.
    pub fn insert(
        &mut self,
        id: impl Into<SmolStr>,
        snapshot: impl Into<VirtualAdapterSnapshot>,
    ) -> Result<(), VirtualAdapterError> {
        let id = id.into();
        let mut snapshot = snapshot.into();
        let revision = VirtualRevision {
            generation: snapshot.generation(),
            revision: snapshot.revision(),
        };
        let mut leases = FxHashMap::default();
        let mut positions = FxHashMap::default();
        if let Some(old) = self.entries.get(&id) {
            if revision.generation < old.revision.generation
                || revision.generation == old.revision.generation
                    && (revision.revision <= old.revision.revision || old.snapshot.is_none())
            {
                return Err(VirtualAdapterError::StaleRevision);
            }
            if revision.generation == old.revision.generation {
                let registered = old
                    .leases
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                for (key, proof) in registered {
                    if proof.strong_count() != 0
                        && let Some(position) = snapshot.item_indices(&key)?
                    {
                        positions.insert(key.clone(), position);
                        leases.insert(key, proof);
                    }
                }
            }
        }
        if let SnapshotData::Window(window) = &mut snapshot.data {
            window.check_revision()?;
            window.resolve_persisted_keys(|lease| {
                lease
                    .matches(revision.generation, leases.get(lease.key())?)
                    .then(|| positions[lease.key()])
            });
        }
        self.entries.insert(
            id,
            AdapterEntry {
                revision,
                snapshot: Some(snapshot),
                leases: Arc::new(Mutex::new(leases)),
            },
        );
        Ok(())
    }

    /// Removes a registered adapter and reports whether it existed.
    pub fn remove(&mut self, id: &str) -> bool {
        self.entries.get_mut(id).is_some_and(|entry| {
            entry.leases = Default::default();
            entry.snapshot.take().is_some()
        })
    }

    /// Returns the current snapshot for the registered adapter.
    pub fn get(&self, id: &str) -> Option<&VirtualAdapterSnapshot> {
        self.entries.get(id)?.snapshot.as_ref()
    }

    /// Returns the last published provider revision, including after removal.
    pub fn last_revision(&self, id: &str) -> Option<VirtualRevision> {
        self.entries.get(id).map(|entry| entry.revision)
    }

    /// Captures a key for persistence or reveal, including a key outside the realized window.
    pub fn lease_key(
        &mut self,
        id: &str,
        key: VirtualItemKey,
    ) -> Result<Option<VirtualKeyLease>, VirtualAdapterError> {
        let Some(entry) = self.entries.get(id) else {
            return Ok(None);
        };
        let Some(snapshot) = &entry.snapshot else {
            return Ok(None);
        };
        if snapshot.item_indices(&key)?.is_none() {
            return Ok(None);
        }
        Ok(self.lease_admitted_key(id, key))
    }

    pub(crate) fn lease_admitted_key(
        &self,
        id: &str,
        key: VirtualItemKey,
    ) -> Option<VirtualKeyLease> {
        let entry = self.entries.get(id)?;
        let mut leases = entry.leases.lock().unwrap_or_else(PoisonError::into_inner);
        let proof = leases.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
            let proof = Arc::new(());
            leases.insert(key.clone(), Arc::downgrade(&proof));
            proof
        });
        Some(VirtualKeyLease {
            generation: entry.revision.generation,
            key,
            proof,
        })
    }

    pub(crate) fn contains_key_lease(&self, id: &str, lease: &VirtualKeyLease) -> bool {
        self.entries.get(id).is_some_and(|entry| {
            entry
                .leases
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(lease.key())
                .is_some_and(|proof| lease.matches(entry.revision.generation, proof))
        })
    }

    /// Resolves the request against the latest staged provider revision.
    /// Removal of a key or replacement of its provider expires the request permanently.
    pub fn resolve_key_lease(
        &self,
        id: &str,
        lease: &VirtualKeyLease,
    ) -> Result<Option<(usize, Option<usize>)>, VirtualAdapterError> {
        let Some(entry) = self.entries.get(id) else {
            return Ok(None);
        };
        if let Some(snapshot) = &entry.snapshot
            && self.contains_key_lease(id, lease)
        {
            snapshot.item_indices(lease.key())
        } else {
            Ok(None)
        }
    }
}

#[derive(Debug)]
pub(super) struct ViewportOwner {
    pub(super) tier: ViewportTier,
    pub(super) adapter: SmolStr,
    pub(super) snapshot: Option<VirtualAdapterSnapshot>,
}

impl ViewportOwner {
    pub(super) fn is_adapter(&self) -> bool {
        matches!(self.tier, ViewportTier::Adapter(_))
    }
}

impl PartialEq for ViewportOwner {
    fn eq(&self, other: &Self) -> bool {
        self.tier == other.tier && self.adapter == other.adapter
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ViewportTier {
    Authored,
    Slot,
    Rows,
    Adapter(u64),
}

#[derive(Debug, Clone)]
pub(super) struct VirtualRow {
    pub(super) loop_site: SmolStr,
    pub(super) adapter: SmolStr,
    pub(super) generation: u64,
    pub(super) key: VirtualItemKey,
    pub(super) root: usize,
    pub(super) fixed: bool,
    pub(super) reusable: bool,
    pub(super) region: Option<VirtualRegion>,
    pub(super) fields: Box<[VirtualFieldSource]>,
}

#[derive(Debug)]
pub(super) struct VirtualOccupancy {
    pub(super) parent: NodeId,
    pub(super) row: Box<VirtualRow>,
    pub(super) lease: VirtualRowLease,
}

impl VirtualRow {
    fn identity(&self) -> (&SmolStr, &SmolStr, u64, &VirtualItemKey, usize, bool) {
        (
            &self.loop_site,
            &self.adapter,
            self.generation,
            &self.key,
            self.root,
            self.fixed,
        )
    }

    pub(super) fn slot_class(&self) -> (SmolStr, SmolStr, u64, usize, bool) {
        (
            self.loop_site.clone(),
            self.adapter.clone(),
            self.generation,
            self.root,
            self.fixed,
        )
    }
}

impl PartialEq for VirtualRow {
    fn eq(&self, other: &Self) -> bool {
        self.identity() == other.identity()
    }
}

impl Eq for VirtualRow {}

impl Hash for VirtualRow {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        self.identity().hash(hasher);
    }
}

#[derive(Debug)]
pub(super) struct VirtualLoop {
    pub(super) adapter: AdapterDescriptor,
    pub(super) budget: WindowBudget,
    pub(super) topology_limit: usize,
    pub(super) viewport: Option<Span>,
    pub(super) direct_viewport_child: bool,
}

#[derive(Debug, Default)]
pub(super) struct VirtualSites {
    pub(super) loops: FxHashMap<Span, VirtualLoop>,
    pub(super) viewports: FxHashMap<Span, (AdapterDescriptor, WindowBudget)>,
}

pub(super) fn virtual_budget(node: &Node, field: &str) -> Parsed<Option<u32>> {
    node.prop(field)
        .map(|entry| {
            match entry.value {
                PropExpr::Literal(UiValue::U64(value)) => u32::try_from(value).ok(),
                _ => None,
            }
            .ok_or_else(|| {
                let name = field.strip_prefix("@virtual-").unwrap_or(field);
                invalid(entry.span, format!("invalid virtual {name} budget"))
            })
        })
        .transpose()
}

impl CompiledModule {
    pub(super) fn compile_virtual_sites(&mut self) -> Checked<()> {
        let mut pending: Vec<_> = self
            .source
            .declarations("template")
            .map(|node| (node, None))
            .collect();
        let mut authored = Vec::new();
        while let Some((node, viewport)) = pending.pop() {
            let mut child_viewport = viewport;
            if let Some(entry) = node.prop("@virtual-adapter") {
                authored.push((node, entry, viewport));
                if node.tag != "virtual-for" {
                    child_viewport = Some(node);
                }
            }
            pending.extend(node.children.iter().map(|child| (child, child_viewport)));
        }
        if authored.is_empty() {
            return Ok(());
        }
        let limits = self
            .sandbox
            .as_ref()
            .map_or_else(SandboxLimits::default, |sandbox| sandbox.policy.limits);
        let mut sites = VirtualSites::default();
        let mut frozen_axes = FxHashMap::default();
        let mut descriptors = FxHashMap::default();
        for tag in &self.custom_tags {
            if let Some(descriptor) = tag.authoring_descriptor()
                && !descriptor.adapters.is_empty()
            {
                crate::schema::validate_descriptor(&descriptor)
                    .map_err(|error| invalid(Span::default(), error.to_string()))?;
                for adapter in descriptor.adapters {
                    Span::default().ensure(
                        descriptors
                            .insert(adapter.id.clone(), (*tag, adapter))
                            .is_none(),
                        "duplicate virtual adapter descriptor ID",
                    )?;
                }
            }
        }
        for (node, entry, viewport) in authored {
            let id = entry.need(
                entry.as_str(),
                "virtual adapter requires a literal descriptor ID",
            )?;
            let (tag, adapter) =
                entry.need(descriptors.get(id), "unknown virtual adapter descriptor")?;
            if node.tag == "virtual-for" {
                node.span.ensure(
                    node.text("@index")
                        .is_none_or(|index| Some(index) != node.text("item")),
                    "virtual item and index require distinct names",
                )?;
                let (frozen_rows, frozen_cols) = if let Some(viewport) = viewport {
                    entry.span.ensure(
                        viewport.text("@virtual-adapter") == Some(id),
                        "virtual viewport and loop must use the same adapter descriptor",
                    )?;
                    frozen_axes[&viewport.span]
                } else {
                    (0, 0)
                };
                let overscan = virtual_budget(node, "overscan")?.unwrap_or(0);
                let (rows, columns, capacity) = if adapter.dimensions == 2 {
                    let (rows, cols) =
                        (virtual_budget(node, "rows")?, virtual_budget(node, "cols")?);
                    let (Some(rows), Some(cols)) = (rows, cols) else {
                        return Err(invalid(
                            node.span,
                            "two-dimensional virtual loop requires rows and cols",
                        )
                        .into());
                    };
                    node.span.ensure(
                        overscan < rows.min(cols),
                        "virtual loop overscan must be smaller than each axis capacity",
                    )?;
                    node.span.ensure(
                        frozen_rows <= rows && frozen_cols <= cols,
                        "virtual viewport frozen axes exceed the loop axis capacities",
                    )?;
                    let cells = rows
                        .checked_mul(cols)
                        .filter(|_| adapter.admit_axes(rows, cols, frozen_rows, frozen_cols))
                        .ok_or_else(|| {
                            invalid(node.span, "virtual loop axes exceed the descriptor budget")
                        })?;
                    (rows as usize, Some(cols as usize), cells as usize)
                } else {
                    let capacity = virtual_budget(node, "capacity")?.ok_or_else(|| {
                        invalid(node.span, "one-dimensional virtual loop requires capacity")
                    })?;
                    node.span.ensure(
                        overscan < capacity && capacity <= adapter.capacity,
                        "virtual loop capacity or overscan exceeds the descriptor budget",
                    )?;
                    (capacity as usize, None, capacity as usize)
                };
                limits.check(SandboxLimit::ForItems, capacity, node.span)?;
                let topology_limit = self.virtual_topology(&node.children, node.span, adapter)?;
                node.span.ensure(
                    topology_limit > 0,
                    "virtual loop requires a retained row root",
                )?;
                let nodes = capacity
                    .checked_mul(topology_limit)
                    .ok_or_else(|| invalid(node.span, "virtual loop topology budget overflow"))?;
                limits.check(SandboxLimit::Nodes, nodes, node.span)?;
                sites.loops.insert(
                    node.span,
                    VirtualLoop {
                        adapter: adapter.clone(),
                        budget: WindowBudget {
                            rows,
                            columns,
                            cells: capacity,
                            frozen_rows: frozen_rows as usize,
                            frozen_columns: frozen_cols as usize,
                            overscan: overscan as usize,
                        },
                        topology_limit,
                        viewport: viewport.map(|node| node.span),
                        direct_viewport_child: viewport.is_some_and(|viewport| {
                            viewport
                                .children
                                .iter()
                                .any(|child| std::ptr::eq(child, node))
                        }),
                    },
                );
            } else {
                let expected = adapter.viewport.as_str();
                entry.span.ensure(
                    tag.matches_name(&node.tag)
                        && (expected == "root" || node.text("part") == Some(expected)),
                    "virtual adapter is not registered for this viewport",
                )?;
                let rows = virtual_budget(node, "@virtual-frozen-rows")?;
                let cols = virtual_budget(node, "@virtual-frozen-cols")?;
                entry.span.ensure(
                    adapter.dimensions == 2 || rows.is_none() && cols.is_none(),
                    "virtual viewport frozen axes require a two-dimensional adapter descriptor",
                )?;
                let (rows, cols) = (rows.unwrap_or(0), cols.unwrap_or(0));
                if adapter.dimensions == 2 {
                    entry.span.ensure(
                        adapter.admit_axes(rows.max(1), cols.max(1), rows, cols),
                        "virtual viewport frozen axes exceed the descriptor budget",
                    )?;
                }
                frozen_axes.insert(node.span, (rows, cols));
                if let Some(guard) = node.prop("@virtual-when") {
                    let kind = guard
                        .literal()
                        .as_ref()
                        .map(ValueKind::from)
                        .or_else(|| self.expression(guard)?.static_kind(|_| None));
                    guard.span.ensure(
                        kind.is_none_or(|kind| kind == ValueKind::Bool),
                        "virtual viewport guard must be Boolean",
                    )?;
                }
                let capacity = adapter.capacity as usize;
                sites.viewports.insert(
                    node.span,
                    (
                        adapter.clone(),
                        WindowBudget {
                            rows: capacity,
                            columns: (adapter.dimensions == 2).then_some(capacity),
                            cells: capacity,
                            frozen_rows: rows as usize,
                            frozen_columns: cols as usize,
                            overscan: 0,
                        },
                    ),
                );
            }
        }
        self.virtual_sites = sites;
        Ok(())
    }

    fn virtual_topology(
        &self,
        nodes: &[Node],
        span: Span,
        adapter: &AdapterDescriptor,
    ) -> Parsed<usize> {
        let mut total = 0_usize;
        let fixed = adapter.topology == AdapterTopology::Fixed;
        for node in nodes
            .iter()
            .filter(|node| super::expand::projected_content(node))
        {
            span.ensure(
                node.prop("@virtual-adapter").is_none(),
                "virtual row cannot own another virtual adapter",
            )?;
            span.ensure(
                node.tag != "slot",
                "virtual row contains unbounded or projected topology",
            )?;
            if fixed {
                span.ensure(
                    node.prop("when").is_none() && (!is_flow(&node.tag) || node.tag == "use"),
                    "fixed virtual row cannot change topology",
                )?;
            }
            let count = if node.tag == "use" {
                span.ensure(
                    node.children.is_empty(),
                    "virtual row templates require a closed topology",
                )?;
                let name = self.template_name(node.span.file_id, node.name()?);
                let Some(Template::Compiled(index)) = self.templates.get(&name) else {
                    return Err(invalid(node.span, "unknown virtual row template"));
                };
                self.virtual_topology(&self.source.declarations[*index].children, span, adapter)?
            } else if node.tag == "for" {
                let bound = virtual_budget(node, "@bounded-max")?.ok_or_else(|| {
                    invalid(
                        node.span,
                        "virtual row contains unbounded topology; expected @bounded",
                    )
                })? as usize;
                bound
                    .checked_mul(self.virtual_topology(&node.children, span, adapter)?)
                    .ok_or_else(|| invalid(node.span, "virtual loop topology budget overflow"))?
            } else {
                span.ensure(
                    node.tag != "host_slot",
                    "virtual row host children require a reset contract",
                )?;
                if let Some(tag) = self.custom_tag(&node.tag) {
                    let descriptor = tag.authoring_descriptor().ok_or_else(|| {
                        invalid(node.span, "virtual row control requires a reset contract")
                    })?;
                    crate::schema::validate_descriptor(&descriptor)
                        .map_err(|error| invalid(node.span, error.to_string()))?;
                    node.span.ensure(
                        !fixed
                            && descriptor
                                .reset_contract
                                .as_ref()
                                .is_some_and(|reset| reset.id == adapter.reset),
                        "virtual row control requires the bounded adapter's reset contract",
                    )?;
                }
                self.virtual_topology(&node.children, span, adapter)?
                    .checked_add(usize::from(!is_flow(&node.tag)))
                    .ok_or_else(|| invalid(node.span, "virtual loop topology budget overflow"))?
            };
            total = total
                .checked_add(count)
                .ok_or_else(|| invalid(node.span, "virtual loop topology budget overflow"))?;
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::window::{VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle, VirtualRevision};
    use super::*;
    use crate::patch::{
        CustomTagSpec, MountOptions,
        test_support::{BlueprintFixture, annotation, node, prop, px, template},
    };
    use crate::{BlueprintNode, DataStore, UiBlueprint};
    use fret_core::{NodeKind, UiTree};

    #[test]
    fn eager_measured_snapshot_indexes_prefixes_through_the_total_extent() {
        let count = 50_000;
        let snapshot = VirtualAdapterSnapshot::new(
            1,
            1,
            (0..count)
                .map(|row| (ValueKey::U64(row as u64), 0_i64.into()))
                .collect(),
            count - 2..count,
            VirtualRowSize::Measured(
                (0..count)
                    .map(|row| if row % 2 == 0 { 10.0 } else { 15.0 })
                    .collect(),
            ),
        )
        .unwrap();
        let SnapshotData::Eager(eager) = &snapshot.data else {
            panic!("expected an eager snapshot");
        };
        assert_eq!(eager.offsets.len(), count + 1);
        for (index, start) in [
            (0, 0.0),
            (1, 10.0),
            (2, 25.0),
            (count - 1, 624_985.0),
            (count, 625_000.0),
        ] {
            assert_eq!(eager.offsets[index], start);
            assert_eq!(
                snapshot.axis_offset(VirtualAxis::Row, index, true, None),
                Some(start)
            );
        }
        assert_eq!(
            snapshot.axis_offset(VirtualAxis::Row, count + 1, true, None),
            None
        );
    }

    #[test]
    fn provider_replacement_generation_is_independent_of_a_slot_epoch() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, fret_core::NodeStyle::default());
        let first = tree.occupant_id(root).unwrap();
        let mut adapters = VirtualAdapters::default();
        let snapshot = |generation, revision| {
            VirtualAdapterSnapshot::new(
                generation,
                revision,
                vec![(ValueKey::I64(1), UiValue::I64(1))],
                0..1,
                VirtualRowSize::Fixed(18.0),
            )
            .unwrap()
        };
        adapters.insert("rows", snapshot(1, 5)).unwrap();
        tree.retire_occupant(root).unwrap();
        assert!(!first.is_live_in(&tree));
        assert_eq!(adapters.get("rows").unwrap().generation(), 1);

        assert!(adapters.remove("rows"));
        assert!(matches!(
            adapters.insert("rows", snapshot(1, 6)),
            Err(VirtualAdapterError::StaleRevision)
        ));
        let recycled = tree.occupant_id(root).unwrap();
        adapters.insert("rows", snapshot(2, 0)).unwrap();
        assert!(recycled.is_live_in(&tree));
        assert_eq!(adapters.get("rows").unwrap().generation(), 2);
    }

    #[derive(Debug)]
    struct GridKeys {
        revision: VirtualRevision,
        swapped_rows: bool,
    }

    impl VirtualKeyOracle for GridKeys {
        fn revision(&self) -> VirtualRevision {
            self.revision
        }

        fn key_at(
            &self,
            _: VirtualRevision,
            axis: VirtualAxis,
            index: usize,
        ) -> Result<Option<ValueKey>, VirtualAdapterError> {
            let swap = if axis == VirtualAxis::Row && self.swapped_rows && index < 2 {
                1
            } else {
                0
            };
            let id = (index ^ swap) as u64;
            Ok(Some(match axis {
                VirtualAxis::Row => ValueKey::U64(100 + id),
                VirtualAxis::Column => ValueKey::I64(200 + id as i64),
            }))
        }

        fn index_of(
            &self,
            _: VirtualRevision,
            axis: VirtualAxis,
            key: &ValueKey,
        ) -> Result<Option<usize>, VirtualAdapterError> {
            let index = match (axis, key) {
                (VirtualAxis::Row, ValueKey::U64(key)) => key
                    .checked_sub(100)
                    .and_then(|index| usize::try_from(index).ok())
                    .map(|index| {
                        if self.swapped_rows && index < 2 {
                            index ^ 1
                        } else {
                            index
                        }
                    }),
                (VirtualAxis::Column, ValueKey::I64(key)) => key
                    .checked_sub(200)
                    .and_then(|index| usize::try_from(index).ok()),
                _ => None,
            };
            Ok(index)
        }
    }

    fn grid_descriptor() -> crate::schema::TagDescriptor {
        let mut result =
            CustomTagSpec::new("grid_viewport", &[]).descriptor("audit", 1, "audit.grid");
        result.adapters.push(AdapterDescriptor {
            id: "grid".into(),
            viewport: "root".into(),
            topology: AdapterTopology::Fixed,
            dimensions: 2,
            capacity: 4,
            row_type: None,
            cell_type: Some("Int".into()),
            writable_fields: Default::default(),
            reset: "reset".into(),
            lease: "lease".into(),
        });
        result
    }

    fn grid(revision: u64, columns: Range<usize>, bad_value: bool) -> VirtualWindowSnapshot {
        let version = VirtualRevision {
            generation: 1,
            revision,
        };
        let keys = Arc::new(GridKeys {
            revision: version,
            swapped_rows: revision != 1,
        });
        let axis = |visible| VirtualAxisWindow {
            count: 1_000_000,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(18.0),
        };
        VirtualWindowSnapshot::new(
            version,
            keys,
            axis(1..2),
            axis(columns).into(),
            (0..2).flat_map(|row| {
                [0, 2].into_iter().map(move |column| VirtualWindowItem {
                    row,
                    column: Some(column),
                    value: if bad_value {
                        "wrong".into()
                    } else {
                        UiValue::I64((row * 100 + column) as i64)
                    },
                    fields: vec![],
                })
            }),
        )
        .unwrap()
    }

    fn grid_viewport(
        fixture: &BlueprintFixture,
        sized: bool,
        cell: BlueprintNode,
    ) -> BlueprintNode {
        let mut policy = vec![
            prop("key", "viewport"),
            prop("@virtual-adapter", "grid"),
            prop("@virtual-frozen-rows", 1_u64),
            prop("@virtual-frozen-cols", 1_u64),
        ];
        if sized {
            policy.extend([
                prop("width", px(25.0)),
                prop("height", px(25.0)),
                prop("pointer-filter", "ignore-self"),
            ]);
        }
        let cells = fixture.typed(
            node(
                "virtual-for",
                [
                    prop("item", "cell"),
                    prop("@index", "index"),
                    prop("@virtual-adapter", "grid"),
                    prop("rows", 2_u64),
                    prop("cols", 2_u64),
                ],
                [cell],
            ),
            "Int",
        );
        node("grid_viewport", policy, [cells])
    }

    fn bounded_viewport(
        fixture: &BlueprintFixture,
        grid: bool,
        row: BlueprintNode,
    ) -> BlueprintNode {
        let mut budget = vec![prop("item", "row"), prop("@virtual-adapter", "bounded")];
        if grid {
            budget.extend([prop("rows", 1_u64), prop("cols", 1_u64)]);
        } else {
            budget.push(prop("capacity", 1_u64));
        }
        let rows = fixture.typed(node("virtual-for", budget, [row]), "WritableRow");
        node(
            "bounded_viewport",
            [prop("@virtual-adapter", "bounded"), prop("key", "viewport")],
            [rows],
        )
    }

    #[test]
    fn grid_mount_uses_ordered_business_keys_and_frozen_regions() {
        use crate::expr::{CompiledExpr, tests::interpolate};
        let fixture = BlueprintFixture::default();
        let separator = |text: &str| CompiledExpr::literal(text.into());
        let value = interpolate([
            fixture.path("index"),
            separator(":"),
            fixture.path("cell.row_key"),
            separator("/"),
            fixture.path("cell.col_key"),
            separator(":"),
            fixture.path("cell.row_index"),
            separator("/"),
            fixture.path("cell.col_index"),
            separator(":"),
            fixture.path("cell.region"),
            separator(":"),
            fixture.path("cell.value"),
        ]);
        let text = node("text", [fixture.expression(Some("value"), value)], []);
        let viewport = grid_viewport(&fixture, false, text);
        let program = fixture
            .finish([template("Main", [viewport])])
            .compile(&[
                CustomTagSpec::new("grid_viewport", &[]).with_authoring_descriptor(grid_descriptor)
            ])
            .unwrap();
        let mut adapters = VirtualAdapters::default();
        adapters.insert("grid", grid(1, 2..3, false)).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                adapters,
            )
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        let offscreen = VirtualItemKey::Cell {
            row: ValueKey::U64(100),
            column: ValueKey::I64(900_200),
        };
        let snapshot = mounted
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .as_window()
            .unwrap();
        assert_eq!(
            snapshot.item_indices(&offscreen).unwrap(),
            Some((0, Some(900_000)))
        );
        assert!(snapshot.item(0, Some(900_000)).is_none());
        let first = tree.children(viewport).to_vec();
        assert_eq!(
            first
                .iter()
                .map(|&id| mounted.virtual_cell_region(&tree, id))
                .collect::<Vec<_>>(),
            [
                VirtualRegion::Corner,
                VirtualRegion::ColumnHeader,
                VirtualRegion::RowHeader,
                VirtualRegion::Body
            ]
            .map(Some),
        );
        let lease = mounted.virtual_row_lease(&tree, first[0]).unwrap();
        let texts = |tree: &UiTree| {
            tree.children(viewport)
                .iter()
                .map(|&child| {
                    let Some(NodeKind::Text(text)) = tree.kind(child) else {
                        panic!("expected cell text")
                    };
                    text.to_string()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            texts(&tree),
            [
                "0:100/200:0/0:Corner:0",
                "1:100/202:0/2:ColumnHeader:2",
                "2:101/200:1/0:RowHeader:100",
                "3:101/202:1/2:Body:102",
            ]
        );
        mounted
            .set_virtual_adapter("grid", grid(2, 1..3, false))
            .unwrap();
        assert!(mounted.flush(&mut tree, &mut store).is_err());
        assert_eq!(tree.children(viewport), first);
        assert!(mounted.accepts_virtual_row_lease(&tree, lease));
        mounted
            .set_virtual_adapter("grid", grid(3, 2..3, true))
            .unwrap();
        assert!(mounted.flush(&mut tree, &mut store).is_err());
        assert_eq!(tree.children(viewport), first);
        mounted
            .set_virtual_adapter("grid", grid(4, 2..3, false))
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.children(viewport),
            &first[2..]
                .iter()
                .chain(&first[..2])
                .copied()
                .collect::<Vec<_>>()
        );
        assert_eq!(texts(&tree)[2], "2:100/200:1/0:RowHeader:100");
        assert!(mounted.accepts_virtual_row_lease(&tree, lease));
        let snapshot = mounted
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .as_window()
            .unwrap();
        assert_eq!(
            snapshot.item_indices(&offscreen).unwrap(),
            Some((1, Some(900_000)))
        );
    }

    #[test]
    fn deferred_drop_revalidates_both_virtual_occupants_across_surfaces() {
        use crate::GuardedVirtualDrop;
        use fret_core::{
            UiAction,
            input::{ChangeSource, DragKindId, DragPayload, DropZone, SurfaceOrigin},
        };

        let fixture = BlueprintFixture::default();
        let viewport = bounded_viewport(&fixture, false, node("box", [], []));
        let program = fixture
            .finish([template("Main", [viewport])])
            .compile(&[CustomTagSpec::new("bounded_viewport", &[])
                .with_authoring_descriptor(rows_descriptor)])
            .unwrap();
        let mount = || {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mut adapters = VirtualAdapters::default();
            adapters.insert("bounded", write_row(1, 0, vec![])).unwrap();
            let mounted = program
                .mount_with_virtual_adapters(
                    &mut tree,
                    &mut store,
                    "Main",
                    MountOptions::default(),
                    adapters,
                )
                .unwrap();
            let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
            (tree, store, mounted, viewport)
        };
        let (mut source_tree, mut source_store, mut source_mount, source_viewport) = mount();
        let (mut target_tree, mut target_store, mut target_mount, target_viewport) = mount();
        let source = source_tree.children(source_viewport)[0];
        let target = target_tree.children(target_viewport)[0];
        let action = |source_tree: &UiTree, target_tree: &mut UiTree| UiAction::DragEnd {
            source,
            payload: DragPayload {
                kind: DragKindId(1),
                handles: Default::default(),
                effect: Default::default(),
                text: None,
            },
            source_kind: ChangeSource::Mouse,
            surface: SurfaceOrigin {
                tree: source_tree.id(),
                root: source_tree.interaction_root(source),
            },
            destination: target_tree
                .capture_drop_destination(
                    target_tree.interaction_root(target),
                    target,
                    DropZone::Inside,
                )
                .unwrap()
                .destination(),
        };
        let capture = |source_mount: &crate::patch::MountedBlueprint,
                       source_tree: &UiTree,
                       target_mount: &crate::patch::MountedBlueprint,
                       target_tree: &mut UiTree| {
            GuardedVirtualDrop::capture(
                action(source_tree, target_tree),
                (source_mount, source_tree),
                (target_mount, target_tree),
            )
            .unwrap()
        };
        let valid = capture(&source_mount, &source_tree, &target_mount, &mut target_tree);
        assert_eq!(
            valid.into_valid_action((&source_mount, &source_tree), (&target_mount, &target_tree)),
            Some(action(&source_tree, &mut target_tree)),
        );
        let stale_target = capture(&source_mount, &source_tree, &target_mount, &mut target_tree);
        target_mount
            .set_virtual_adapter("bounded", write_row(2, 1, vec![]))
            .unwrap();
        target_mount
            .flush(&mut target_tree, &mut target_store)
            .unwrap();
        assert_eq!(target_tree.children(target_viewport), &[target]);
        assert!(
            stale_target
                .into_valid_action((&source_mount, &source_tree), (&target_mount, &target_tree))
                .is_none()
        );

        let stale_source = capture(&source_mount, &source_tree, &target_mount, &mut target_tree);
        for (revision, row) in [(2, 1), (3, 0)] {
            source_mount
                .set_virtual_adapter("bounded", write_row(revision, row, vec![]))
                .unwrap();
            source_mount
                .flush(&mut source_tree, &mut source_store)
                .unwrap();
            assert_eq!(source_tree.children(source_viewport), &[source]);
        }
        assert!(
            stale_source
                .into_valid_action((&source_mount, &source_tree), (&target_mount, &target_tree))
                .is_none()
        );
    }

    #[test]
    fn positioned_virtual_grid_clips_layout_and_hits_at_frozen_edges() {
        use crate::frame::SurfaceFrameInput;
        use fret_core::{NodeId, layout::ViewportMetrics, text::TextLayoutCache};
        use fret_render::Rect;

        let fixture = BlueprintFixture::default();
        let cell = node(
            "box",
            [
                prop("inset", px(5.0)),
                prop("margin", px(3.0)),
                prop("width", px(4.0)),
                prop("height", px(4.0)),
            ],
            [],
        );
        let viewport = grid_viewport(&fixture, true, cell);
        let program = fixture
            .finish([template("Main", [viewport])])
            .compile(&[
                CustomTagSpec::new("grid_viewport", &[]).with_authoring_descriptor(grid_descriptor)
            ])
            .unwrap();
        let snapshot = |revision, column_offset| {
            grid(revision, 2..3, false)
                .with_grid_geometry([25.0, 25.0], [(1, -8.0)], [(2, column_offset)])
                .unwrap()
        };
        let mut adapters = VirtualAdapters::default();
        adapters.insert("grid", snapshot(1, -8.0)).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                adapters,
            )
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        let frame =
            SurfaceFrameInput::new(mounted.root(), ViewportMetrics::new([40.0, 40.0]), 1.0, 0.0);
        let mut text = TextLayoutCache::new();
        frame.layout(&mut tree, &mut text);
        let [corner, column_header, row_header, body]: [NodeId; 4] =
            tree.children(viewport).try_into().unwrap();
        assert_eq!(tree.bounds(viewport), Some(Rect::new(0.0, 0.0, 25.0, 25.0)));
        for (node, [x, y]) in [
            (corner, [0.0, 0.0]),
            (column_header, [10.0, 0.0]),
            (row_header, [0.0, 10.0]),
            (body, [10.0, 10.0]),
        ] {
            assert_eq!(tree.bounds(node), Some(Rect::new(x, y, 18.0, 18.0)));
        }
        assert_eq!(tree.hit_test(viewport, [12.0, 12.0]), Some(corner));
        assert_eq!(tree.hit_test(viewport, [21.0, 12.0]), Some(column_header));
        assert_eq!(tree.hit_test(viewport, [12.0, 21.0]), Some(row_header));
        assert_eq!(tree.hit_test(viewport, [21.0, 21.0]), Some(body));
        assert_eq!(tree.hit_test(viewport, [26.0, 21.0]), None);
        assert_eq!(tree.hit_test(viewport, [21.0, 26.0]), None);

        let lease = mounted.virtual_row_lease(&tree, body).unwrap();
        let missing_offset = grid(2, 2..3, false)
            .with_grid_geometry([25.0, 25.0], [(1, -8.0)], [])
            .unwrap();
        mounted.set_virtual_adapter("grid", missing_offset).unwrap();
        assert!(mounted.flush(&mut tree, &mut store).is_err());
        assert_eq!(
            tree.children(viewport),
            [corner, column_header, row_header, body]
        );
        assert_eq!(tree.hit_test(viewport, [21.0, 21.0]), Some(body));
        assert!(mounted.accepts_virtual_row_lease(&tree, lease));

        mounted
            .set_virtual_adapter("grid", snapshot(3, -22.0))
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        frame.layout(&mut tree, &mut text);
        assert_eq!(
            tree.children(viewport),
            [row_header, body, corner, column_header]
        );
        assert_eq!(tree.hit_test(viewport, [12.0, 12.0]), Some(row_header));
        assert_eq!(tree.hit_test(viewport, [21.0, 12.0]), None);
        assert!(mounted.accepts_virtual_row_lease(&tree, lease));

        mounted
            .set_virtual_adapter("grid", snapshot(4, -8.0))
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        frame.layout(&mut tree, &mut text);
        assert_eq!(tree.hit_test(viewport, [21.0, 12.0]), Some(body));
        assert!(mounted.accepts_virtual_row_lease(&tree, lease));
    }

    fn rows_descriptor() -> crate::schema::TagDescriptor {
        let mut result =
            CustomTagSpec::new("bounded_viewport", &[]).descriptor("audit", 1, "audit.rows");
        result.adapters.push(AdapterDescriptor {
            id: "bounded".into(),
            viewport: "root".into(),
            topology: AdapterTopology::Bounded,
            dimensions: 1,
            capacity: 1,
            row_type: Some("WritableRow".into()),
            cell_type: None,
            writable_fields: ["label".into()].into(),
            reset: "audit.reset".into(),
            lease: "audit.lease".into(),
        });
        result.types.push(crate::schema::TypeDescriptor {
            id: "WritableRow".into(),
            codec: "record".into(),
            fields: vec![crate::schema::FieldDescriptor {
                key: "label".into(),
                kind: "String".into(),
                nullable: false,
                required: true,
                writable: true,
            }],
        });
        result
    }

    fn vector_rows_descriptor() -> crate::schema::TagDescriptor {
        let mut descriptor = rows_descriptor();
        descriptor.adapters[0].writable_fields = ["x".into()].into();
        descriptor.types[0].fields[0].key = "x".into();
        descriptor.types[0].fields[0].kind = "Number".into();
        descriptor
    }

    fn vector_cells_descriptor() -> crate::schema::TagDescriptor {
        let mut descriptor = vector_rows_descriptor();
        let adapter = &mut descriptor.adapters[0];
        adapter.dimensions = 2;
        adapter.cell_type = adapter.row_type.take();
        descriptor
    }

    fn row_window(
        revision: u64,
        visible: Range<usize>,
        items: impl IntoIterator<Item = VirtualWindowItem>,
    ) -> VirtualWindowSnapshot {
        let version = VirtualRevision {
            generation: 1,
            revision,
        };
        VirtualWindowSnapshot::new(
            version,
            Arc::new(GridKeys {
                revision: version,
                swapped_rows: false,
            }),
            VirtualAxisWindow {
                count: 3,
                visible,
                sticky: vec![],
                pinned: vec![],
                sizes: VirtualAxisSize::Fixed(18.0),
            },
            None,
            items,
        )
        .unwrap()
    }

    fn write_row(
        revision: u64,
        row: usize,
        fields: Vec<VirtualFieldSource>,
    ) -> VirtualWindowSnapshot {
        row_window(
            revision,
            row..row + 1,
            [VirtualWindowItem {
                row,
                column: None,
                value: UiValue::Object(Arc::new([("label".into(), "data".into())].into())),
                fields,
            }],
        )
    }

    #[test]
    fn writable_row_scope_tracks_a_key_and_source_lifetime() {
        use crate::expr::PathAccess;
        use fret_core::{
            UiAction,
            input::{ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, ValueEdit},
        };
        let fixture = BlueprintFixture::default();
        let value = annotation(
            fixture.write("bind:value", "row.label", fixture.path("row.label")),
            "enter",
        );
        let viewport = bounded_viewport(&fixture, false, node("text_input", [value], []));
        let program = fixture
            .finish([template("Main", [viewport])])
            .compile(&[CustomTagSpec::new("bounded_viewport", &[])
                .with_authoring_descriptor(rows_descriptor)])
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let a = store.path("rows.a.label");
        let b = store.path("rows.b.label");
        let new_a = store.path("rows.new-a.label");
        assert!(store.set(a, "first".into()));
        assert!(store.set(b, "second".into()));
        assert!(store.set(new_a, "new source".into()));
        let source = |store: &DataStore, path, generation| {
            VirtualFieldSource::new(store, "label", PathAccess::whole(path), generation).unwrap()
        };
        let mut inputs = VirtualAdapters::default();
        inputs
            .insert("bounded", write_row(1, 0, vec![source(&store, a, 1)]))
            .unwrap();
        let options = MountOptions {
            track_changes: true,
            ..Default::default()
        };
        let mut mounted = program
            .mount_with_virtual_adapters(&mut tree, &mut store, "Main", options, inputs)
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        let editor = tree.children(viewport)[0];
        let first = mounted
            .virtual_write_scope(&tree, &store, editor, a)
            .unwrap();
        assert_eq!(first.key(), &VirtualItemKey::Row(ValueKey::U64(100)));
        assert_eq!(first.source().generation(), 1);
        assert!(
            mounted
                .virtual_write_scope(&tree, &store, editor, b)
                .is_none()
        );
        let _ = mounted.take_delta(&mut store);
        assert!(tree.edit_bound_value(
            editor,
            "value",
            ValueEdit {
                mode: EditMode::Absolute("edited".into()),
                phase: EditPhase::Commit,
                trigger: CommitPolicy::Enter,
                source_kind: ChangeSource::Programmatic,
            }
        ));
        let action = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .find(|action| {
                matches!(action, UiAction::SetPath { path, mode: EditMode::Absolute(value), .. }
                if *path == a && *value == UiValue::from("edited"))
            })
            .unwrap();
        assert_eq!(
            mounted.virtual_write_scope_for_action(&tree, &store, &action),
            Some(first.clone())
        );
        tree.set_focus(Some(editor));
        let _ = tree.dispatch(
            mounted.root(),
            InputEvent::ImePreedit {
                text: "draft".into(),
                selection_utf16: None,
            },
            Default::default(),
        );
        let draft = tree.text_edit(editor).unwrap().draft().to_owned();
        assert!(tree.marked_range_utf16(editor).is_some());
        assert!(store.set(a, "host refresh".into()));
        mounted
            .set_virtual_adapter("bounded", write_row(2, 0, vec![source(&store, a, 1)]))
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(viewport), &[editor]);
        assert!(mounted.accepts_virtual_write_scope(&tree, &store, editor, &first));
        assert!(mounted.accepts_virtual_write_action(&tree, &store, &action, &first));
        assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
        assert!(tree.marked_range_utf16(editor).is_some());
        assert!(
            !mounted
                .take_delta(&mut store)
                .sessions_reset
                .contains(&editor)
        );

        mounted
            .set_virtual_adapter("bounded", row_window(3, 0..2, []))
            .unwrap();
        assert!(mounted.hard_reset_state(&mut tree, &mut store).is_err());
        assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
        assert!(tree.marked_range_utf16(editor).is_some());
        assert!(mounted.take_delta(&mut store).sessions_reset.is_empty());

        mounted
            .set_virtual_adapter("bounded", write_row(4, 1, vec![source(&store, b, 1)]))
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(viewport), &[editor]);
        assert!(!mounted.accepts_virtual_write_scope(&tree, &store, editor, &first));
        assert!(!mounted.accepts_virtual_write_action(&tree, &store, &action, &first));
        assert!(tree.marked_range_utf16(editor).is_none());
        assert!(
            mounted
                .take_delta(&mut store)
                .sessions_reset
                .contains(&editor)
        );
        mounted
            .set_virtual_adapter("bounded", write_row(5, 0, vec![source(&store, a, 1)]))
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(viewport), &[editor]);
        assert!(!mounted.accepts_virtual_write_scope(&tree, &store, editor, &first));
        assert!(!mounted.accepts_virtual_write_action(&tree, &store, &action, &first));
        let returning = mounted
            .virtual_write_scope(&tree, &store, editor, a)
            .unwrap();
        assert_ne!(returning.lease(), first.lease());
        mounted
            .set_virtual_adapter("bounded", write_row(6, 0, vec![source(&store, new_a, 2)]))
            .unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(viewport), &[editor]);
        assert!(!mounted.accepts_virtual_write_scope(&tree, &store, editor, &returning));
        assert_eq!(
            mounted
                .virtual_write_scope(&tree, &store, editor, new_a)
                .unwrap()
                .source()
                .generation(),
            2
        );
    }

    #[test]
    fn deferred_row_write_keeps_the_verified_vector_channel() {
        check_deferred_virtual_write(false);
    }

    #[test]
    fn deferred_cell_write_keeps_both_business_keys_and_the_verified_vector_channel() {
        check_deferred_virtual_write(true);
    }

    fn check_deferred_virtual_write(grid: bool) {
        use crate::expr::PathAccess;
        use fret_core::{
            UiAction,
            input::{ChangeSource, CommitPolicy, EditMode, EditPhase, ValueEdit},
            value::VectorChannel,
        };
        let (path, descriptor) = if grid {
            ("row.value.x", vector_cells_descriptor as fn() -> _)
        } else {
            ("row.x", vector_rows_descriptor as fn() -> _)
        };
        let fixture = BlueprintFixture::default();
        let value = fixture.write("bind:value", path, fixture.path(path));
        let viewport = bounded_viewport(&fixture, grid, node("text_input", [value], []));
        let program = fixture
            .finish([template("Main", [viewport])])
            .compile(&[
                CustomTagSpec::new("bounded_viewport", &[]).with_authoring_descriptor(descriptor)
            ])
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let vector = store.path("rows.a.position");
        let baseline = UiValue::Vec2([1.0, 2.0]);
        assert!(store.set(vector, baseline.clone()));
        let revision = VirtualRevision {
            generation: 1,
            revision: 1,
        };
        let target = PathAccess {
            base: vector,
            channel: Some(VectorChannel::X),
        };
        let axis = VirtualAxisWindow {
            count: 1,
            visible: 0..1,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(18.0),
        };
        let snapshot = VirtualWindowSnapshot::new(
            revision,
            Arc::new(GridKeys {
                revision,
                swapped_rows: false,
            }),
            axis.clone(),
            grid.then_some(axis),
            [VirtualWindowItem {
                row: 0,
                column: grid.then_some(0),
                value: UiValue::Object(Arc::new([("x".into(), UiValue::F64(1.0))].into())),
                fields: vec![VirtualFieldSource::new(&store, "x", target, 1).unwrap()],
            }],
        )
        .unwrap();
        let mut inputs = VirtualAdapters::default();
        inputs.insert("bounded", snapshot).unwrap();
        let mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                inputs,
            )
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        let editor = tree.children(viewport)[0];
        assert!(tree.edit_bound_value(
            editor,
            "value",
            ValueEdit {
                mode: EditMode::Absolute(UiValue::F64(9.0)),
                phase: EditPhase::Commit,
                trigger: CommitPolicy::Change,
                source_kind: ChangeSource::Programmatic,
            }
        ));
        let [action]: [UiAction; 1] = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let scope = mounted
            .virtual_write_scope_for_action(&tree, &store, &action)
            .unwrap();
        let row = ValueKey::U64(100);
        let key = if grid {
            VirtualItemKey::Cell {
                row,
                column: ValueKey::I64(200),
            }
        } else {
            VirtualItemKey::Row(row)
        };
        assert_eq!(scope.key(), &key);
        assert_eq!(scope.source().target(), target);
        assert!(store.set(vector, UiValue::Vec2([1.0, 42.0])));
        assert!(mounted.accepts_virtual_write_action(&tree, &store, &action, &scope));
        let mut wrong_channel = action.clone();
        if let UiAction::SetPath { channel, .. } = &mut wrong_channel {
            *channel = Some(VectorChannel::Y);
        }
        assert!(!mounted.accepts_virtual_write_action(&tree, &store, &wrong_channel, &scope));
        let UiAction::SetPath {
            path,
            channel: Some(channel),
            mode,
            ..
        } = action
        else {
            panic!("expected a canonical channel write");
        };
        assert_eq!((path, channel), (vector, VectorChannel::X));
        assert_eq!(
            mode.apply_channel(channel, &baseline, store.get(vector).unwrap()),
            Some(UiValue::Vec2([9.0, 42.0]))
        );
    }

    fn reset_control() -> crate::schema::TagDescriptor {
        let mut descriptor =
            CustomTagSpec::new("audit_control", &[]).descriptor("audit", 1, "audit.control");
        descriptor.reset_contract = Some(crate::schema::ResetDescriptor {
            id: "audit.reset".into(),
            revoke: ["focus".into(), "input".into()].into(),
            restore: ["local".into()].into(),
        });
        descriptor
    }

    #[test]
    fn bounded_nested_loop_checks_actual_length_before_recycle() {
        let source = |bounded| -> UiBlueprint {
            let fixture = BlueprintFixture::default();
            let mut loop_entries = vec![
                fixture.read("in", "host.items"),
                prop("item", "item"),
                prop("key", "id"),
            ];
            if bounded {
                loop_entries.push(prop("@bounded-max", 2_u64));
            }
            let nested = node(
                "for",
                loop_entries,
                [node("text", [fixture.read("value", "item.label")], [])],
            );
            let viewport = bounded_viewport(&fixture, false, node("audit_control", [], [nested]));
            fixture.finish([template("Main", [viewport])])
        };
        let tags = [
            CustomTagSpec::new("bounded_viewport", &[]).with_authoring_descriptor(rows_descriptor),
            CustomTagSpec::new("audit_control", &[]).with_authoring_descriptor(reset_control),
        ];
        let program = source(true).compile(&tags).unwrap();
        assert!(
            source(false)
                .compile(&tags)
                .unwrap_err()
                .message
                .contains("expected @bounded")
        );
        let no_reset = [tags[0], CustomTagSpec::new("audit_control", &[])];
        assert!(
            source(true)
                .compile(&no_reset)
                .unwrap_err()
                .message
                .contains("reset contract")
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path("host.items");
        let items = |n| {
            UiValue::List(
                (0..n)
                    .map(|index| {
                        UiValue::Object(Arc::new(
                            [
                                ("id".into(), UiValue::I64(index)),
                                ("label".into(), "nested".into()),
                            ]
                            .into(),
                        ))
                    })
                    .collect(),
            )
        };
        assert!(store.set(path, items(2)));
        let mut inputs = VirtualAdapters::default();
        inputs.insert("bounded", write_row(1, 0, vec![])).unwrap();
        let mut mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                inputs,
            )
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        let controller = tree.children(viewport)[0];
        let lease = mounted.virtual_row_lease(&tree, controller).unwrap();
        assert_eq!(tree.children(controller).len(), 2);
        assert!(store.set(path, items(3)));
        let error = mounted.flush(&mut tree, &mut store).unwrap_err();
        assert!(error.to_string().contains("exceeds its @bounded maximum"));
        assert_eq!(tree.children(controller).len(), 2);
        assert!(mounted.accepts_virtual_row_lease(&tree, lease));
    }
}
