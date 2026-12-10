//! Binds game projections to authored parts of a retained surface.

use std::sync::atomic::{AtomicBool, Ordering};

use fret_base::{ControlProjector, MountedParts, Projection};
use fret_core::{
    Direction, NodeId, OccupantId, PseudoState, UiTree, UiValue,
    layout::Length,
    semantics::{ControlSemantics, SemanticsNumeric, SemanticsRole},
    text::TextContent,
};
use fret_data::{
    DataStore, InstanceId, PathKey,
    patch::{CustomTagSpec, MountDelta, MountedBlueprint},
    schema::{ControlMetadata, PartId, PartSpec, ProjectionSpec},
    store::{StoreError, StoreId},
};
use fret_render::{Affine2d, DrawList};
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

use crate::{
    combat::{
        CombatFeed, DamageNumberPool, FeedEntry, FeedLane, MAX_DAMAGE_GLYPHS, format_damage_into,
    },
    compass::CompassProjection,
    resource_bar::ResourceBarProjection,
    spatial::{WorldMarkerPlacement, WorldMarkerProjection},
    telemetry::ThreatRing,
    unit,
};

const FILL_PARTS: [PartId; 4] = [
    PartId("current"),
    PartId("ghost_trail"),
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
const COMBAT_FEED: CustomTagSpec = slot_tag("game_combat_feed");
const WORLD_MARKERS: CustomTagSpec = slot_tag("game_world_markers");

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
pub const GAME_TAGS: &[CustomTagSpec] = &[
    RESOURCE,
    COMPASS,
    THREATS,
    DAMAGE,
    COMBAT_FEED,
    WORLD_MARKERS,
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HudMountError {
    #[error("HUD binding requires its live, tracked blueprint mount and its owning tree and store")]
    WrongMount,
    #[error("node {0:?} is not a live, registered game tag")]
    UnknownTag(NodeId),
    #[error("missing HUD part {0}")]
    MissingPart(&'static str),
    #[error("HUD slot {0:?} needs a nonnegative integer item_key")]
    InvalidSlot(NodeId),
    #[error("HUD slot index {0} is used more than once")]
    DuplicateSlot(usize),
}

#[derive(Debug)]
struct SlotText {
    occupant: OccupantId,
    // Only the ownership flag is shared through `&self`; the text lives in the exclusive tree.
    written: AtomicBool,
}

impl SlotText {
    fn is_current(&self, tree: &UiTree, value: &str) -> bool {
        matches!(tree.text_content(self.occupant.node), Some(TextContent::Plain(current)) if current == value)
    }

    fn write(&self, tree: &mut UiTree, value: SmolStr) {
        if tree
            .set_text_decorative_fixed(self.occupant.node, value)
            .is_ok()
        {
            self.written.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Debug)]
struct SlotPart {
    index: usize,
    carrier: OccupantId,
    release_opacity: f32,
    text: Option<SlotText>,
}

#[derive(Debug)]
enum PaintParts {
    Fills([OccupantId; 4]),
    Slots(Vec<SlotPart>),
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
        let projects_text = spec.tag == DAMAGE.tag || spec.tag == COMBAT_FEED.tag;
        let mut slots = Vec::new();
        for node in parts.nodes(SLOT) {
            let index = match mounted.active_prop(store, node, "item_key") {
                Some(UiValue::Str(value)) => value.parse::<usize>().ok(),
                Some(UiValue::I64(value)) => usize::try_from(value).ok(),
                Some(UiValue::U64(value)) => usize::try_from(value).ok(),
                _ => None,
            }
            .ok_or(HudMountError::InvalidSlot(node))?;
            let carrier = tree
                .occupant_id(node)
                .ok_or(HudMountError::InvalidSlot(node))?;
            let (release_opacity, text) = if projects_text {
                let opacity = match mounted
                    .active_prop(store, node, "opacity")
                    .and_then(|value| value.length())
                {
                    Some(Length::Px(value)) => value.clamp(0.0, 1.0),
                    _ => 1.0,
                };
                let text = find_slot_text(tree, mounted, node)
                    .and_then(|text| tree.occupant_id(text))
                    .map(|occupant| SlotText {
                        occupant,
                        written: AtomicBool::new(false),
                    });
                (opacity, text)
            } else {
                (1.0, None)
            };
            slots.push(SlotPart {
                index,
                carrier,
                release_opacity,
                text,
            });
        }
        slots.sort_unstable_by_key(|slot| slot.index);
        if let Some(pair) = slots.windows(2).find(|pair| pair[0].index == pair[1].index) {
            return Err(HudMountError::DuplicateSlot(pair[0].index));
        }
        Ok(Self::Slots(slots))
    }

    fn contains(&self, occupant: OccupantId) -> bool {
        match self {
            Self::Fills(fills) => fills.contains(&occupant),
            Self::Slots(slots) => slots.iter().any(|slot| slot.carrier == occupant),
        }
    }

    fn release(
        &self,
        tree: &mut UiTree,
        channel: fret_core::AttrChannel,
        next: Option<&Self>,
        combat_feed: bool,
    ) {
        let mut release_carrier = |part: OccupantId, opacity| {
            if part.is_live_in(tree) && !next.is_some_and(|next| next.contains(part)) {
                paint(tree, part, Affine2d::IDENTITY, opacity);
                tree.clear_state_attr_channel(part.node, channel);
                if combat_feed {
                    tree.set_control_semantics(part.node, None);
                }
            }
        };
        match self {
            Self::Fills(fills) => {
                for &fill in fills {
                    release_carrier(fill, None);
                }
            }
            Self::Slots(slots) => {
                for slot in slots {
                    release_carrier(slot.carrier, Some(slot.release_opacity));
                }
                let retained = match next {
                    Some(Self::Slots(slots)) => slots.as_slice(),
                    _ => &[],
                };
                for text in slots.iter().filter_map(|slot| slot.text.as_ref()) {
                    if !text.written.load(Ordering::Relaxed) || !text.occupant.is_live_in(tree) {
                        continue;
                    }
                    if let Some(next) = retained
                        .iter()
                        .filter_map(|slot| slot.text.as_ref())
                        .find(|next| next.occupant == text.occupant)
                    {
                        next.written.store(true, Ordering::Relaxed);
                    } else {
                        let _ = tree.set_text_decorative_fixed(text.occupant.node, "");
                    }
                }
            }
        }
    }
}

fn find_slot_text(tree: &UiTree, mounted: &MountedBlueprint, root: NodeId) -> Option<NodeId> {
    if matches!(tree.text_content(root), Some(TextContent::Plain(_))) {
        return Some(root);
    }
    let mut stack: SmallVec<[NodeId; 8]> = tree.children(root).iter().rev().copied().collect();
    while let Some(node) = stack.pop() {
        // Stop at nested controls, host boundaries, and focusable interactive subtrees so a slot
        // carrier never overwrites an embedded button or nested widget's label text.
        if mounted
            .tag(node)
            .is_some_and(|tag| !is_slot_layout_tag(tag))
        {
            continue;
        }
        if tree
            .style(node)
            .is_some_and(|style| style.focus_mode != fret_core::FocusMode::None)
        {
            continue;
        }
        if matches!(tree.text_content(node), Some(TextContent::Plain(_))) {
            return Some(node);
        }
        stack.extend(tree.children(node).iter().rev().copied());
    }
    None
}

fn is_slot_layout_tag(tag: &str) -> bool {
    matches!(
        tag,
        "frame" | "row" | "col" | "flow" | "stack" | "text" | "grid"
    )
}

fn is_descendant_of(tree: &UiTree, mut node: NodeId, ancestor: NodeId) -> bool {
    if node == ancestor {
        return true;
    }
    while let Some(parent) = tree.parent(node) {
        if parent == ancestor {
            return true;
        }
        node = parent;
    }
    false
}

/// Projection binding for one instance of a tag in [`GAME_TAGS`]. The host owns the controller.
///
/// Parts are fixed-layout paint carriers within the tag's coordinate system. Give each resource
/// fill the full track width, center compass slots on the tape, and put the threat artwork above
/// its slot's rotation origin. A slot's `item_key` indexes the caller's markers or pool. The
/// carrier's transform and (for slots) opacity are driven by this binding. Place decorative
/// styling and motion inside the carrier. Set `hit: .none` on passive tags.
///
/// For paint-only damage updates, use a `host_slot` carrier with a host-owned decorative text
/// child. Give that text child fixed pixel dimensions, clipping, and single-line typography.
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
        let projector = ControlProjector::with_channel(tree, "fret.game");
        if spec.tag == COMBAT_FEED.tag
            && let PaintParts::Slots(slots) = &paint_parts
        {
            for slot in slots {
                project_feed_slot(tree, projector.channel(), slot.carrier, false);
            }
        }
        Ok(Self {
            instance: mounted.root_instance(),
            store: store.id(),
            root,
            spec,
            parts,
            projector,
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
        let slot_text_changed = self.slots_need_refresh(tree, delta);
        if rebound
            || slot_text_changed
            || root != self.root
            || self.paint_parts.is_none()
            || delta
                .props_changed
                .iter()
                .any(|&node| self.parts.owns(tree, node))
        {
            self.root = root;
            let next = PaintParts::read(tree, store, mounted, &self.parts, self.spec);
            let channel = self.projector.channel();
            if self.spec.tag == COMBAT_FEED.tag
                && let Ok(PaintParts::Slots(slots)) = &next
            {
                for slot in slots {
                    if !self
                        .paint_parts
                        .as_ref()
                        .is_some_and(|old| old.contains(slot.carrier))
                    {
                        project_feed_slot(tree, channel, slot.carrier, false);
                    }
                }
            }
            if let Some(old) = self.paint_parts.take() {
                old.release(
                    tree,
                    channel,
                    next.as_ref().ok(),
                    self.spec.tag == COMBAT_FEED.tag,
                );
            }
            self.paint_parts = Some(next?);
        }
        Ok(())
    }

    /// Releases these controller-owned projections, including any parts still in the tree.
    pub fn detach(&mut self, tree: &mut UiTree) {
        if self.root.tree == tree.id() {
            let channel = self.projector.channel();
            if let Some(parts) = self.paint_parts.take() {
                parts.release(tree, channel, None, self.spec.tag == COMBAT_FEED.tag);
            }
            self.parts.clear(tree, &self.projector);
        }
    }

    fn slots_need_refresh(&self, tree: &UiTree, delta: &MountDelta) -> bool {
        let Some(PaintParts::Slots(slots)) = self.paint_parts.as_ref() else {
            return false;
        };
        if slots.iter().any(|slot| {
            slot.text
                .as_ref()
                .is_some_and(|text| !text.occupant.is_live_in(tree))
        }) {
            return true;
        }
        delta
            .spawned
            .iter()
            .chain(&delta.dirty_parents)
            .chain(&delta.reordered)
            .chain(&delta.parts_changed)
            .copied()
            .any(|node| is_descendant_of(tree, node, self.root.node))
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
        let rtl = tree.resolved_layout_direction(self.root.node) == Direction::Rtl;
        for (&part, [start, end]) in fills.iter().zip(spans) {
            let start_x = if rtl { 1.0 - end } else { start };
            let width = tree.local_bounds(part.node).unwrap_or_default().width;
            paint(
                tree,
                part,
                Affine2d::from_cols([end - start, 0.0], [0.0, 1.0], [start_x * width, 0.0]),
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

    /// Creates a draw list with initial storage for a dedicated damage HUD at mount or rebind.
    ///
    /// Reserves for every bound slot addressed by `pool`, including the longest signed critical
    /// label and its transform, clipping, fill, outline, and shadow commands. Reuse the list with
    /// the host's paint and text caches, which warm their own storage separately.
    pub fn damage_draw_list(&self, pool: &DamageNumberPool) -> Option<DrawList> {
        if self.spec.tag != DAMAGE.tag {
            return None;
        }
        let PaintParts::Slots(slots) = self.paint_parts.as_ref()? else {
            return None;
        };
        let peak = slots.partition_point(|slot| slot.index < pool.capacity());
        let labels = slots[..peak]
            .iter()
            .filter(|slot| slot.text.is_some())
            .count();
        const SLOT_COMMANDS: usize = 7;
        let mut list =
            DrawList::with_reserved_floor(peak * SLOT_COMMANDS, labels * MAX_DAMAGE_GLYPHS);
        for _ in 0..peak {
            list.push_transform(Affine2d::IDENTITY.matrix());
        }
        list.clear();
        Some(list)
    }

    /// Projects pooled damage numbers into fixed-box slots using the core decorative text path.
    ///
    /// Updates transform, opacity, `data-critical`, and decorative fixed-box text (`amount` + `!`
    /// on critical hits) using stack-formatted inline `SmolStr`. Layout and shaping behavior
    /// follow the core's fixed-box eligibility and cache admission rules.
    pub fn project_damage(&self, tree: &mut UiTree, pool: &DamageNumberPool) -> bool {
        if DAMAGE.tag != self.spec.tag {
            return false;
        }
        let Some(PaintParts::Slots(slots)) = self.live_parts(tree) else {
            return false;
        };
        let channel = self.projector.channel();
        for slot in slots {
            if let Some(sample) = pool.project(slot.index) {
                paint(
                    tree,
                    slot.carrier,
                    Affine2d::translation(sample.offset),
                    Some(sample.alpha),
                );
                let desired_critical = sample.event.critical.then_some("true");
                if slot.carrier.is_live_in(tree)
                    && tree.state_attr(slot.carrier.node, "data-critical") != desired_critical
                {
                    let _ = tree.set_state_attr(
                        slot.carrier.node,
                        channel,
                        "data-critical",
                        desired_critical,
                    );
                }
                if let Some(text) = &slot.text
                    && text.occupant.is_live_in(tree)
                {
                    let mut buf = [0u8; 23];
                    let formatted = format_damage_into(&mut buf, sample.event);
                    if !text.is_current(tree, formatted) {
                        text.write(tree, SmolStr::new_inline(formatted));
                    }
                }
            } else {
                paint(tree, slot.carrier, Affine2d::IDENTITY, Some(0.0));
                if slot.carrier.is_live_in(tree)
                    && tree
                        .state_attr(slot.carrier.node, "data-critical")
                        .is_some()
                {
                    let _ = tree.set_state_attr(slot.carrier.node, channel, "data-critical", None);
                }
            }
        }
        true
    }

    /// Projects a rolling `CombatFeed` lane into pre-pooled fixed-box text rows without relayout.
    ///
    /// `format_entry` writes UTF-8 bytes into a caller-supplied 64-byte stack buffer and returns
    /// the byte count. Rows up to 23 bytes store inline in `SmolStr` with zero heap allocations;
    /// longer rows (`24..=64` bytes) allocate heap storage only when a slot's text changes.
    /// If the formatted slice splits a multi-byte UTF-8 character, it is trimmed to the longest
    /// valid UTF-8 prefix (or cleared to `""` if no valid prefix exists).
    pub fn project_combat_feed<K, T>(
        &self,
        tree: &mut UiTree,
        feed: &CombatFeed<K, T>,
        lane: FeedLane,
        mut format_entry: impl FnMut(&FeedEntry<K, T>, &mut [u8; 64]) -> usize,
    ) -> bool {
        if COMBAT_FEED.tag != self.spec.tag {
            return false;
        }
        let Some(PaintParts::Slots(slots)) = self.live_parts(tree) else {
            return false;
        };
        let channel = self.projector.channel();
        let mut entries = feed.entries(lane).enumerate().peekable();
        for slot in slots {
            if !slot.carrier.is_live_in(tree) {
                continue;
            }
            while entries.peek().is_some_and(|(index, _)| *index < slot.index) {
                entries.next();
            }
            let entry = entries
                .next_if(|(index, _)| *index == slot.index)
                .map(|(_, entry)| entry);
            project_feed_slot(tree, channel, slot.carrier, entry.is_some());
            if let Some(entry) = entry
                && let Some(text) = &slot.text
                && text.occupant.is_live_in(tree)
            {
                let mut buf = [0u8; 64];
                let len = format_entry(entry, &mut buf).min(buf.len());
                let valid_len = match std::str::from_utf8(&buf[..len]) {
                    Ok(_) => len,
                    Err(err) => err.valid_up_to(),
                };
                let formatted = std::str::from_utf8(&buf[..valid_len]).unwrap_or("");
                if !text.is_current(tree, formatted) {
                    let value = if formatted.len() <= 23 {
                        SmolStr::new_inline(formatted)
                    } else {
                        SmolStr::new(formatted)
                    };
                    text.write(tree, value);
                }
            }
        }
        true
    }

    /// Projects pooled world-space markers with offscreen edge pinning, behind-camera flags,
    /// and ray-depth occlusion fade without triggering Taffy relayout.
    pub fn project_world_markers(
        &self,
        tree: &mut UiTree,
        markers: &[Option<WorldMarkerProjection>],
    ) -> bool {
        if WORLD_MARKERS.tag != self.spec.tag {
            return false;
        }
        let Some(PaintParts::Slots(slots)) = self.live_parts(tree) else {
            return false;
        };
        let channel = self.projector.channel();
        for slot in slots {
            if let Some(marker) = markers.get(slot.index).copied().flatten() {
                let (transform, offscreen, behind_camera) = match marker.placement {
                    WorldMarkerPlacement::Onscreen(pos) => {
                        (Affine2d::translation(pos), false, false)
                    }
                    WorldMarkerPlacement::Offscreen(indicator) => {
                        let (sin, cos) = indicator.angle_rad.sin_cos();
                        (
                            Affine2d::from_cols([cos, sin], [-sin, cos], indicator.position),
                            true,
                            indicator.behind_camera,
                        )
                    }
                };
                let opacity = if marker.occluded { 0.35 } else { 1.0 };
                paint(tree, slot.carrier, transform, Some(opacity));
                if slot.carrier.is_live_in(tree) {
                    sync_bool_attr(
                        tree,
                        slot.carrier.node,
                        channel,
                        "data-offscreen",
                        offscreen,
                    );
                    sync_bool_attr(
                        tree,
                        slot.carrier.node,
                        channel,
                        "data-behind-camera",
                        behind_camera,
                    );
                    sync_bool_attr(
                        tree,
                        slot.carrier.node,
                        channel,
                        "data-occluded",
                        marker.occluded,
                    );
                }
            } else {
                paint(tree, slot.carrier, Affine2d::IDENTITY, Some(0.0));
                if slot.carrier.is_live_in(tree) {
                    sync_bool_attr(tree, slot.carrier.node, channel, "data-offscreen", false);
                    sync_bool_attr(
                        tree,
                        slot.carrier.node,
                        channel,
                        "data-behind-camera",
                        false,
                    );
                    sync_bool_attr(tree, slot.carrier.node, channel, "data-occluded", false);
                }
            }
        }
        true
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
        for slot in slots {
            let (transform, opacity) =
                sample(tree, slot.index, slot.carrier.node).unwrap_or((Affine2d::IDENTITY, 0.0));
            paint(tree, slot.carrier, transform, Some(opacity));
        }
        true
    }
}

fn sync_bool_attr(
    tree: &mut UiTree,
    node: NodeId,
    channel: fret_core::AttrChannel,
    key: &str,
    active: bool,
) {
    let desired = active.then_some("true");
    if tree.state_attr(node, key) != desired {
        let _ = tree.set_state_attr(node, channel, key, desired);
    }
}

fn project_feed_slot(
    tree: &mut UiTree,
    channel: fret_core::AttrChannel,
    part: OccupantId,
    active: bool,
) {
    let (status, opacity) = if active {
        ("active", 1.0)
    } else {
        ("vacant", 0.0)
    };
    paint(tree, part, Affine2d::IDENTITY, Some(opacity));
    if tree.state_attr(part.node, "data-state") != Some(status) {
        let _ = tree.set_state_attr(part.node, channel, "data-state", Some(status));
    }
    tree.set_control_semantics(
        part.node,
        (!active).then(|| ControlSemantics {
            inert: true,
            ..ControlSemantics::default()
        }),
    );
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
