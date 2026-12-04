use std::{ops::Range, sync::Arc};

use fret_core::NodeId;
use rustc_hash::FxHashMap;
use smol_str::SmolStr;
use thiserror::Error;

use super::{CompiledModule, Template, is_flow};
use crate::blueprint::{BlueprintNode as Node, Parsed, SourceSpan as Span, SpanCheck, invalid};
use crate::sandbox::{Checked, SandboxLimit, SandboxLimits};
use crate::schema::{AdapterDescriptor, AdapterTopology};
use crate::{UiValue, ValueKey, ValueKind};

/// The size model supplied by a virtual adapter, in logical pixels.
#[derive(Debug, Clone)]
pub enum VirtualRowSize {
    Fixed(f32),
    Measured(Arc<[f32]>),
}

#[derive(Debug, Error)]
pub enum VirtualAdapterError {
    #[error("invalid virtual adapter window or row size")]
    InvalidWindow,
    #[error("virtual adapter keys must be unique nonempty strings or integers")]
    InvalidKey,
    #[error("virtual adapter generation or revision is stale")]
    StaleRevision,
}

/// Identifies one logical occupant of a retained Native virtual row root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VirtualRowLease(pub(super) NodeId, pub(super) u64);

/// An immutable revision of an adapter's rows, global key index, and visible window.
#[derive(Debug, Clone)]
pub struct VirtualAdapterSnapshot {
    generation: u64,
    revision: u64,
    rows: Arc<[(ValueKey, UiValue)]>,
    lookup: Arc<FxHashMap<ValueKey, usize>>,
    visible: Range<usize>,
    sizes: VirtualRowSize,
}

impl VirtualAdapterSnapshot {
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
        let mut lookup = FxHashMap::with_capacity_and_hasher(rows.len(), Default::default());
        for (index, (key, _)) in rows.iter().enumerate() {
            let stable = match key {
                ValueKey::I64(_) | ValueKey::U64(_) => true,
                ValueKey::Str(value) => !value.is_empty(),
                _ => false,
            };
            if !stable || lookup.insert(key.clone(), index).is_some() {
                return Err(VirtualAdapterError::InvalidKey);
            }
        }
        Ok(Self {
            generation,
            revision,
            rows: rows.into(),
            lookup: Arc::new(lookup),
            visible,
            sizes,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn key_at(&self, index: usize) -> Option<&ValueKey> {
        Some(&self.rows.get(index)?.0)
    }

    pub fn lookup(&self, key: &ValueKey) -> Option<usize> {
        self.lookup.get(key).copied()
    }

    pub fn row_at(&self, index: usize) -> Option<&UiValue> {
        Some(&self.rows.get(index)?.1)
    }

    pub fn row_size(&self, index: usize) -> Option<f32> {
        self.rows.get(index)?;
        match &self.sizes {
            VirtualRowSize::Fixed(size) => Some(*size),
            VirtualRowSize::Measured(sizes) => sizes.get(index).copied(),
        }
    }

    pub fn visible(&self) -> Range<usize> {
        self.visible.clone()
    }

    pub(super) fn window(
        &self,
        capacity: usize,
        overscan: usize,
        span: Span,
    ) -> Parsed<Range<usize>> {
        let window = if self.visible.is_empty() {
            self.visible()
        } else {
            self.visible.start.saturating_sub(overscan)
                ..self
                    .visible
                    .end
                    .saturating_add(overscan)
                    .min(self.row_count())
        };
        span.ensure(window.len() <= capacity, "virtual window exceeds capacity")?;
        for index in window.clone() {
            span.ensure(
                self.key_at(index).and_then(|key| self.lookup(key)) == Some(index),
                "virtual key lookup disagrees with snapshot order",
            )?;
        }
        Ok(window)
    }
}

/// A mount's host-injected virtual input. Increment the revision when either the data or window
/// changes. A different provider or an attachment after removal uses a new generation.
#[derive(Debug, Default)]
pub struct VirtualAdapters {
    entries: FxHashMap<SmolStr, (u64, u64, Option<VirtualAdapterSnapshot>)>,
}

impl VirtualAdapters {
    pub fn insert(
        &mut self,
        id: impl Into<SmolStr>,
        snapshot: VirtualAdapterSnapshot,
    ) -> Result<(), VirtualAdapterError> {
        let id = id.into();
        let version = (snapshot.generation(), snapshot.revision());
        if self
            .entries
            .get(&id)
            .is_some_and(|(generation, revision, active)| {
                let old = (*generation, *revision);
                version <= old || active.is_none() && version.0 == old.0
            })
        {
            return Err(VirtualAdapterError::StaleRevision);
        }
        self.entries
            .insert(id, (version.0, version.1, Some(snapshot)));
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.entries
            .get_mut(id)
            .is_some_and(|(_, _, entry)| entry.take().is_some())
    }

    pub fn get(&self, id: &str) -> Option<&VirtualAdapterSnapshot> {
        self.entries.get(id)?.2.as_ref()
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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct VirtualRow {
    pub(super) loop_site: SmolStr,
    pub(super) adapter: SmolStr,
    pub(super) generation: u64,
    pub(super) key: ValueKey,
    pub(super) root: usize,
    pub(super) fixed: bool,
}

#[derive(Debug)]
pub(super) struct VirtualOccupancy {
    pub(super) parent: NodeId,
    pub(super) row: Box<VirtualRow>,
    pub(super) lease: VirtualRowLease,
}

impl VirtualRow {
    pub(super) fn slot_class(&self) -> (SmolStr, SmolStr, u64, usize) {
        (
            self.loop_site.clone(),
            self.adapter.clone(),
            self.generation,
            self.root,
        )
    }
}

#[derive(Debug)]
pub(super) struct VirtualLoop {
    pub(super) adapter: AdapterDescriptor,
    pub(super) capacity: usize,
    pub(super) overscan: usize,
    pub(super) topology_limit: usize,
}

#[derive(Debug, Default)]
pub(super) struct VirtualSites {
    pub(super) loops: FxHashMap<Span, VirtualLoop>,
    pub(super) viewports: FxHashMap<Span, AdapterDescriptor>,
}

impl CompiledModule {
    pub(super) fn compile_virtual_sites(&mut self) -> Checked<()> {
        if !self.source.native {
            return Ok(());
        }
        let mut pending: Vec<_> = self.source.declarations("template").collect();
        let mut authored = Vec::new();
        while let Some(node) = pending.pop() {
            pending.extend(&node.children);
            if let Some(entry) = node.prop("@virtual-adapter") {
                authored.push((node, entry));
            }
        }
        if authored.is_empty() {
            return Ok(());
        }
        let limits = self
            .sandbox
            .as_ref()
            .map_or_else(SandboxLimits::default, |sandbox| sandbox.policy.limits);
        let mut sites = VirtualSites::default();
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
        for (node, entry) in authored {
            let id = entry.need(
                entry.as_str(),
                "virtual adapter requires a literal descriptor ID",
            )?;
            let (tag, adapter) =
                entry.need(descriptors.get(id), "unknown virtual adapter descriptor")?;
            if node.tag == "virtual-for" {
                let budget = |name| {
                    node.prop(name)
                        .and_then(|entry| match entry.value {
                            crate::blueprint::PropExpr::Literal(UiValue::U64(value)) => {
                                usize::try_from(value).ok()
                            }
                            _ => None,
                        })
                        .ok_or_else(|| invalid(node.span, format!("invalid virtual loop {name}")))
                };
                let capacity = budget("capacity")?;
                let overscan = budget("overscan")?;
                node.span.ensure(
                    overscan < capacity && capacity <= adapter.capacity as usize,
                    "virtual loop capacity or overscan exceeds the descriptor budget",
                )?;
                limits.check(SandboxLimit::ForItems, capacity, node.span)?;
                let fixed = adapter.topology == AdapterTopology::Fixed;
                let topology_limit = self.virtual_topology(&node.children, node.span, fixed)?;
                node.span.ensure(
                    topology_limit > 0,
                    "virtual loop requires a retained row root",
                )?;
                limits.check(
                    SandboxLimit::Nodes,
                    capacity.saturating_mul(topology_limit),
                    node.span,
                )?;
                sites.loops.insert(
                    node.span,
                    VirtualLoop {
                        adapter: adapter.clone(),
                        capacity,
                        overscan,
                        topology_limit,
                    },
                );
            } else {
                let expected = adapter.viewport.as_str();
                entry.span.ensure(
                    tag.matches_name(&node.tag)
                        && (expected == "root" || node.text("part") == Some(expected)),
                    "virtual adapter is not registered for this viewport",
                )?;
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
                sites.viewports.insert(node.span, adapter.clone());
            }
        }
        self.virtual_sites = sites;
        Ok(())
    }

    fn virtual_topology(&self, nodes: &[Node], span: Span, fixed: bool) -> Parsed<usize> {
        let mut total = 0_usize;
        for node in nodes
            .iter()
            .filter(|node| super::expand::projected_content(node))
        {
            span.ensure(
                node.prop("@virtual-adapter").is_none(),
                "virtual row cannot own another virtual adapter",
            )?;
            span.ensure(
                !matches!(node.tag.as_str(), "for" | "slot"),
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
                self.virtual_topology(&self.source.declarations[*index].children, span, fixed)?
            } else {
                span.ensure(
                    self.custom_tag(&node.tag).is_none() && node.tag != "host_slot",
                    "virtual row host children require a reset contract",
                )?;
                usize::from(!is_flow(&node.tag)).saturating_add(self.virtual_topology(
                    &node.children,
                    span,
                    fixed,
                )?)
            };
            total = total.saturating_add(count);
        }
        Ok(total)
    }
}
