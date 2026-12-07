//! Binds game projections to authored parts of a retained surface.

use fret_base::{ControlProjector, MountedParts, Projection};
use fret_core::{
    NodeId, OccupantId, PseudoState, UiTree, UiValue,
    semantics::{SemanticsNumeric, SemanticsRole},
};
use fret_data::{
    DataStore, InstanceId, PathKey,
    patch::{CustomTagSpec, MountDelta, MountedBlueprint},
    schema::{ControlMetadata, PartId, PartSpec, ProjectionSpec},
    store::{StoreError, StoreId},
};
use fret_render::Affine2d;
use smallvec::SmallVec;
use thiserror::Error;

use crate::{
    combat::DamageNumberPool, compass::CompassProjection, resource_bar::ResourceBarProjection,
    telemetry::ThreatRing, unit,
};

const FILL_PARTS: [PartId; 4] = [
    PartId("current"),
    PartId("ghost-trail"),
    PartId("preview"),
    PartId("shield"),
];
const SLOT: PartId = PartId("slot");
const SLOT_PARTS: &[PartSpec] = &[PartSpec::optional(SLOT.0)];
const RESOURCE: CustomTagSpec = CustomTagSpec::new("game_resource_bar", &[])
    .with_parts(&[
        PartSpec::required(FILL_PARTS[0].0).with_max_count(1),
        PartSpec::required(FILL_PARTS[1].0).with_max_count(1),
        PartSpec::required(FILL_PARTS[2].0).with_max_count(1),
        PartSpec::required(FILL_PARTS[3].0).with_max_count(1),
    ])
    .with_control_metadata(
        &[],
        &[ProjectionSpec {
            part: None,
            role: SemanticsRole::ProgressIndicator,
            pseudo_states: PseudoState::empty(),
            state_attrs: &[],
        }],
    )
    .with_projected_contract("fret-game", 1);
const COMPASS: CustomTagSpec = slot_tag("game_compass_tape");
const THREATS: CustomTagSpec = slot_tag("game_threat_ring");
const DAMAGE: CustomTagSpec = slot_tag("game_damage_numbers");

const fn slot_tag(name: &'static str) -> CustomTagSpec {
    CustomTagSpec::new(name, &[])
        .with_parts(SLOT_PARTS)
        .with_control_behavior(ControlMetadata {
            keyed_parts: &[SLOT],
            ..ControlMetadata::EMPTY
        })
        .with_projected_contract("fret-game", 1)
}

/// Register these with the host's other custom tags when compiling a HUD skin.
pub const GAME_TAGS: &[CustomTagSpec] = &[RESOURCE, COMPASS, THREATS, DAMAGE];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HudMountError {
    #[error("HUD binding requires its live, tracked blueprint mount and its owning tree and store")]
    WrongMount,
    #[error("node {0:?} is not a live, registered game tag")]
    UnknownTag(NodeId),
    #[error("missing HUD part {0}")]
    MissingPart(&'static str),
    #[error("HUD slot {0:?} needs a nonnegative integer item-key")]
    InvalidSlot(NodeId),
    #[error("HUD slot index {0} is used more than once")]
    DuplicateSlot(usize),
}

#[derive(Debug)]
enum PaintParts {
    Fills([OccupantId; 4]),
    Slots(SmallVec<[(usize, OccupantId); 8]>),
}

impl PaintParts {
    fn read(
        tree: &UiTree,
        store: &DataStore,
        mounted: &MountedBlueprint,
        parts: &MountedParts,
        spec: &CustomTagSpec,
    ) -> Result<Self, HudMountError> {
        if spec.tag == RESOURCE.tag {
            let resolve = |part: PartId| {
                parts
                    .part(part)
                    .and_then(|node| tree.occupant_id(node))
                    .ok_or(HudMountError::MissingPart(part.0))
            };
            let [current, ghost, preview, shield] = FILL_PARTS;
            return Ok(Self::Fills([
                resolve(current)?,
                resolve(ghost)?,
                resolve(preview)?,
                resolve(shield)?,
            ]));
        }
        let mut slots = SmallVec::new();
        for node in parts.nodes(SLOT) {
            let index = match mounted.active_prop(store, node, "item-key") {
                Some(UiValue::Str(value)) => value.parse::<usize>().ok(),
                Some(UiValue::I64(value)) => usize::try_from(value).ok(),
                Some(UiValue::U64(value)) => usize::try_from(value).ok(),
                _ => None,
            }
            .ok_or(HudMountError::InvalidSlot(node))?;
            let occupant = tree
                .occupant_id(node)
                .ok_or(HudMountError::InvalidSlot(node))?;
            slots.push((index, occupant));
        }
        slots.sort_unstable_by_key(|&(index, _)| index);
        if let Some(pair) = slots.windows(2).find(|pair| pair[0].0 == pair[1].0) {
            return Err(HudMountError::DuplicateSlot(pair[0].0));
        }
        Ok(Self::Slots(slots))
    }

    fn visit(&self, mut f: impl FnMut(OccupantId)) {
        match self {
            Self::Fills(fills) => fills.iter().copied().for_each(f),
            Self::Slots(slots) => slots.iter().for_each(|&(_, part)| f(part)),
        }
    }

    fn contains(&self, occupant: OccupantId) -> bool {
        match self {
            Self::Fills(fills) => fills.contains(&occupant),
            Self::Slots(slots) => slots.iter().any(|&(_, part)| part == occupant),
        }
    }

    fn release(&self, tree: &mut UiTree, next: Option<&Self>) {
        let faded = matches!(self, Self::Slots(_));
        self.visit(|part| {
            if !next.is_some_and(|next| next.contains(part)) {
                paint(tree, part, Affine2d::IDENTITY, faded.then_some(1.0));
            }
        });
    }
}

/// Projection binding for one instance of a tag in [`GAME_TAGS`]. The host owns the controller.
///
/// Parts are fixed-layout paint carriers within the tag's coordinate system. Give each resource
/// fill the full track width, center compass slots on the tape, and put the threat artwork above
/// its slot's rotation origin. A slot's `item-key` indexes the caller's markers or pool. The
/// carrier's transform and (for slots) opacity are driven by this binding. Place decorative
/// styling and motion inside the carrier. Set `pointer-filter: "ignore-tree"` on passive tags.
#[derive(Debug)]
pub struct GameHudMount {
    instance: InstanceId,
    store: StoreId,
    root: OccupantId,
    spec: &'static CustomTagSpec,
    parts: MountedParts,
    projector: ControlProjector,
    paint_parts: Option<PaintParts>,
}

impl GameHudMount {
    /// Attaches to a blueprint mounted with change tracking so rebound parts can be synced.
    pub fn attach(
        tree: &mut UiTree,
        store: &DataStore,
        mounted: &MountedBlueprint,
        node: NodeId,
    ) -> Result<Self, HudMountError> {
        if mounted.tree_id() != tree.id() || !mounted.tracks_changes(store) {
            return Err(HudMountError::WrongMount);
        }
        if !mounted.owns_live_node(tree, node) {
            return Err(HudMountError::UnknownTag(node));
        }
        let spec = GAME_TAGS
            .iter()
            .find(|spec| {
                mounted.tag(node) == Some(spec.tag)
                    && mounted
                        .module()
                        .custom_tags()
                        .iter()
                        .any(|tag| tag.is_compatible_with(spec))
            })
            .ok_or(HudMountError::UnknownTag(node))?;
        let root = tree
            .occupant_id(node)
            .ok_or(HudMountError::UnknownTag(node))?;
        let parts = MountedParts::new(tree, mounted, node, spec);
        let paint_parts = PaintParts::read(tree, store, mounted, &parts, spec)?;
        Ok(Self {
            instance: mounted.root_instance(),
            store: store.id(),
            root,
            spec,
            parts,
            projector: ControlProjector::with_channel(tree, "fret.game"),
            paint_parts: Some(paint_parts),
        })
    }

    /// Rebinds affected parts after a tracked mount delta, including compatible hot reloads.
    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mounted: &MountedBlueprint,
        delta: &MountDelta,
    ) -> Result<(), HudMountError> {
        if self.root.tree != tree.id()
            || self.store != store.id()
            || self.instance != mounted.root_instance()
            || mounted.tree_id() != tree.id()
        {
            return Err(HudMountError::WrongMount);
        }
        let node = self.root.node;
        let Some(root) = tree
            .occupant_id(node)
            .filter(|_| mounted.is_live_node(node) && mounted.tag(node) == Some(self.spec.tag))
        else {
            self.detach(tree);
            return Ok(());
        };
        let rebound = self.parts.sync(tree, mounted, delta, &self.projector);
        if rebound
            || root != self.root
            || self.paint_parts.is_none()
            || delta
                .props_changed
                .iter()
                .any(|&node| self.parts.owns(tree, node))
        {
            self.root = root;
            let next = PaintParts::read(tree, store, mounted, &self.parts, self.spec);
            if let Some(old) = self.paint_parts.take() {
                old.release(tree, next.as_ref().ok());
            }
            self.paint_parts = Some(next?);
        }
        Ok(())
    }

    /// Releases these controller-owned projections, including any parts still in the tree.
    pub fn detach(&mut self, tree: &mut UiTree) {
        if self.root.tree == tree.id() {
            if let Some(parts) = self.paint_parts.take() {
                parts.release(tree, None);
            }
            self.parts.clear(tree, &self.projector);
        }
    }

    /// Samples after the initial layout (or a resize) so the paint carriers have their extents.
    /// The progress indicator's label and descriptive text come from the authored root.
    pub fn project_resource(&self, tree: &mut UiTree, sample: ResourceBarProjection) -> bool {
        let Some(PaintParts::Fills(fills)) = self.live_parts(tree) else {
            return false;
        };
        let sample = ResourceBarProjection {
            current: unit(sample.current),
            ghost_trail: unit(sample.ghost_trail),
            preview: unit(sample.preview),
            shield: unit(sample.shield),
        };
        let spans = [
            [0.0, sample.current],
            [0.0, sample.ghost_trail],
            sample.preview_span(),
            [0.0, sample.shield],
        ];
        for (&part, [start, end]) in fills.iter().zip(spans) {
            let width = tree.local_bounds(part.node).unwrap_or_default().width;
            paint(
                tree,
                part,
                Affine2d::from_cols([end - start, 0.0], [0.0, 1.0], [start * width, 0.0]),
                None,
            );
        }
        let mut projection = Projection::default();
        projection.semantics.numeric = Some(SemanticsNumeric {
            value: f64::from(sample.current) * 100.0,
            min: 0.0,
            max: 100.0,
            step: 0.0,
        });
        self.projector.project_part(
            tree,
            &self.parts,
            self.spec.projections(),
            self.root.node,
            None,
            projection,
        )
    }

    /// Positions centered marker carriers on the tape without changing their layout boxes.
    pub fn project_compass(
        &self,
        tree: &mut UiTree,
        markers: &[Option<CompassProjection>],
    ) -> bool {
        self.project_slots(tree, COMPASS.tag, |tree, index, node| {
            let marker = markers.get(index).copied().flatten()?;
            let tape = tree.local_bounds(self.root.node)?.width;
            let marker_width = tree.local_bounds(node)?.width;
            let x = (unit(marker.x) - 0.5) * (tape - marker_width).max(0.0);
            Some((Affine2d::translation([x, 0.0]), 1.0))
        })
    }

    pub fn project_threats(
        &self,
        tree: &mut UiTree,
        ring: &ThreatRing,
        camera_forward: [f32; 3],
    ) -> bool {
        let mut projections = ring.projections(camera_forward);
        let mut next = 0;
        self.project_slots(tree, THREATS.tag, |tree, index, node| {
            if index >= ring.capacity() {
                return None;
            }
            let sample = projections.nth(index - next).flatten();
            next = index + 1;
            let sample = sample?;
            let bounds = tree.local_bounds(node)?;
            let center = [bounds.width * 0.5, bounds.height * 0.5];
            let [cx, cy] = center;
            let (sin, cos) = sample.bearing_rad.sin_cos();
            let offset = [cx - (cx * cos - cy * sin), cy - (cx * sin + cy * cos)];
            let rotation = Affine2d::from_cols([cos, sin], [-sin, cos], offset);
            Some((rotation, sample.alpha))
        })
    }

    pub fn project_damage(&self, tree: &mut UiTree, pool: &DamageNumberPool) -> bool {
        self.project_slots(tree, DAMAGE.tag, |_, index, _| {
            let sample = pool.project(index)?;
            Some((Affine2d::translation(sample.offset), sample.alpha))
        })
    }

    fn live_parts(&self, tree: &UiTree) -> Option<&PaintParts> {
        self.paint_parts
            .as_ref()
            .filter(|_| self.root.is_live_in(tree))
    }

    fn project_slots(
        &self,
        tree: &mut UiTree,
        tag: &str,
        mut sample: impl FnMut(&UiTree, usize, NodeId) -> Option<(Affine2d, f32)>,
    ) -> bool {
        if tag != self.spec.tag {
            return false;
        }
        let Some(PaintParts::Slots(slots)) = self.live_parts(tree) else {
            return false;
        };
        for &(index, part) in slots {
            let (transform, opacity) =
                sample(tree, index, part.node).unwrap_or((Affine2d::IDENTITY, 0.0));
            paint(tree, part, transform, Some(opacity));
        }
        true
    }
}

fn paint(tree: &mut UiTree, part: OccupantId, transform: Affine2d, opacity: Option<f32>) {
    if !part.is_live_in(tree) {
        return;
    }
    tree.set_paint_transform(part.node, Some(transform));
    if let Some(opacity) = opacity
        && let Ok(mut node) = tree.node_mut(part.node)
    {
        let _ = node.set_opacity(opacity);
    }
}

/// Optional typed paths for an authored skin that reads resource ratios via `extern readonly`.
#[derive(Debug, Clone, Copy)]
pub struct ResourceBarPaths {
    store: StoreId,
    ratios: [PathKey<f64>; 4],
}

impl ResourceBarPaths {
    /// Interns `<prefix>.current`, `.ghost_trail`, `.preview`, and `.shield`.
    pub fn bind(store: &mut DataStore, prefix: &str) -> Result<Self, StoreError> {
        Ok(Self {
            store: store.id(),
            ratios: [
                store.try_key(&format!("{prefix}.current"))?,
                store.try_key(&format!("{prefix}.ghost_trail"))?,
                store.try_key(&format!("{prefix}.preview"))?,
                store.try_key(&format!("{prefix}.shield"))?,
            ],
        })
    }

    /// Publishes all four ratios before the host's next binding flush. Reports any changed value.
    pub fn publish(self, store: &mut DataStore, sample: ResourceBarProjection) -> bool {
        if self.store != store.id() {
            return false;
        }
        let mut changed = false;
        for (key, ratio) in self.ratios.into_iter().zip([
            sample.current,
            sample.ghost_trail,
            sample.preview,
            sample.shield,
        ]) {
            changed |= store.set_typed(key, f64::from(unit(ratio)));
        }
        changed
    }
}
