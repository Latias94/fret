//! Adapts the retained mirror to Taffy's layout algorithms for the duration of one solve.

use std::{
    cell::RefCell,
    hash::{BuildHasher, Hash, Hasher},
    iter::successors,
    ops::{Index, IndexMut},
    sync::{Arc, Weak},
};

use rustc_hash::{FxBuildHasher, FxHashMap, FxHasher};
use slotmap::{Key, KeyData, SecondaryMap, SparseSecondaryMap};
use smallvec::SmallVec;
use taffy::geometry::{Rect as Edges, Size};
use taffy::prelude::{Style, length};
use taffy::style::{
    CalcHandle, CompactLength, Contain, Dimension, Display as TaffyDisplay, LengthPercentage,
    LengthPercentageAuto, Overflow,
};
use taffy::tree::ScrollableOverflow;
use taffy::{
    AvailableSpace, CacheTree, DetailedGridInfo, DetailedLayoutInfo, FlexWrap, Layout,
    LayoutContainingBlock, LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput,
    LayoutPartialTree, MaybeResolve, NodeId as TaffyId, ResolveOrZero, RunMode, SizingMode,
    TraversePartialTree, compute_cached_layout, compute_flexbox_layout, compute_grid_layout,
    compute_oof_layout,
};

use super::cache::{LayoutCache, NO_SLOT, Pool, normalize_available};
use super::grid::GridStyleRef;
use super::node::{
    BorderBoxConstraints, sanitize_input, sanitize_output, sanitize_overflow, solver_length,
};
use super::query::ContainerQueries;
use super::split::{SplitFrame, SplitState, fixed_outer_width};
use super::{CalcLengths, Direction, Display, ScrollMode, ViewportMetrics, calc, space_key};
use super::{RootSizing, UnitFlags};
use crate::{
    NodeId, NodeKind,
    runtime::{AxisSizing, ContainerTopology, LayoutNodeFlags, single_cell_track},
    semantics::{A11yChange, A11yChanges},
    tree::{
        DenseColumn, KindColumn, release_column,
        style::{NodeFlags, StyleColumns},
    },
};

const SCRATCH_STYLE: u32 = 1 << 31;
// Bound the number of native flex/grid frames on a 1 MiB test thread stack.
const LAYOUT_SEGMENT_DEPTH: u8 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StyleId(u32);

impl Default for StyleId {
    fn default() -> Self {
        Self(NO_SLOT)
    }
}

impl StyleId {
    fn scratch(self) -> Option<u32> {
        (self.0 != NO_SLOT && self.0 & SCRATCH_STYLE != 0).then_some(self.0 & !SCRATCH_STYLE)
    }
}

thread_local! {
    static STYLE_ARENAS: RefCell<Vec<ResolvedStyles>> = const { RefCell::new(Vec::new()) };
}

/// The tree holds a portable lease, not Taffy's pointer-tagged styles. Taking the arena out
/// before solving also lets user measurement callbacks lay out a different tree on this thread.
#[derive(Debug, Default)]
pub(super) struct StyleLease(Option<Arc<()>>);

impl StyleLease {
    pub(super) fn release_heap_columns(
        self,
        record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    ) {
        let arena = STYLE_ARENAS
            .try_with(|arenas| {
                let mut arenas = arenas.borrow_mut();
                let index = arenas.iter().position(|arena| self.owns(arena))?;
                Some(arenas.swap_remove(index))
            })
            .ok()
            .flatten();
        if let Some(arena) = arena {
            release_column(record, "layout.styles.interned", arena.styles.entries);
            release_column(record, "layout.styles.buckets", arena.styles.buckets);
            release_column(record, "layout.styles.scratch", arena.scratch);
            release_column(record, "layout.styles.popups", arena.popups);
            release_column(record, "layout.styles.calc_views", arena.calc_views);
            release_column(record, "layout.styles.reveals", arena.reveals);
            release_column(record, "layout.styles.split_leads", arena.split_leads);
        }
        release_column(record, "layout.styles.lease", self);
    }

    pub(super) fn checkout(&mut self) -> (ResolvedStyles, bool) {
        let local = STYLE_ARENAS
            .try_with(|arenas| {
                let mut arenas = arenas.borrow_mut();
                arenas.retain(|arena| arena.owner.strong_count() != 0);
                let index = arenas.iter().position(|arena| self.owns(arena))?;
                Some(arenas.swap_remove(index))
            })
            .ok()
            .flatten();
        if let Some(local) = local {
            return (local, false);
        }
        let owner = self.0.insert(Arc::new(()));
        (
            ResolvedStyles {
                owner: Arc::downgrade(owner),
                ..ResolvedStyles::default()
            },
            true,
        )
    }

    pub(super) fn remove(&mut self, node: NodeId, style: StyleId) {
        if style == StyleId::default() || self.0.is_none() {
            return;
        }
        let removed = STYLE_ARENAS
            .try_with(|arenas| {
                let mut arenas = arenas.borrow_mut();
                if let Some(arena) = arenas.iter_mut().find(|arena| self.owns(arena)) {
                    arena.release_style(style);
                    arena.popups.remove(node);
                    arena.calc_views.remove(&calc::node_index(node));
                    arena.remove_reveal(node);
                    arena.split_leads.remove(node);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if !removed {
            self.0 = None;
        }
    }

    fn owns(&self, arena: &ResolvedStyles) -> bool {
        self.0
            .as_ref()
            .is_some_and(|owner| Arc::as_ptr(owner) == arena.owner.as_ptr())
    }
}

impl Drop for StyleLease {
    fn drop(&mut self) {
        self.0 = None;
        let _ = STYLE_ARENAS.try_with(|arenas| {
            let mut arenas = arenas.borrow_mut();
            arenas.retain(|arena| arena.owner.strong_count() != 0);
            if arenas.is_empty() {
                *arenas = Vec::new();
            }
        });
    }
}

#[derive(Debug)]
struct Shared<Value> {
    value: Value,
    fingerprint: Option<u64>,
    users: usize,
}

#[derive(Debug)]
struct Interned<Value> {
    entries: Pool<Shared<Value>>,
    buckets: FxHashMap<u64, SmallVec<[u32; 1]>>,
}

impl<Value> Default for Interned<Value> {
    fn default() -> Self {
        Self {
            entries: Pool::default(),
            buckets: FxHashMap::default(),
        }
    }
}

impl<Value: PartialEq> Interned<Value> {
    fn replace(
        &mut self,
        old: u32,
        value: Value,
        fingerprint: impl FnOnce(&Value) -> Option<u64>,
    ) -> u32 {
        if self.get(old) == Some(&value) {
            return old;
        }
        self.release(old);
        let fingerprint = fingerprint(&value);
        if let Some(key) = fingerprint
            && let Some(bucket) = self.buckets.get(&key)
            && let Some(id) = bucket
                .iter()
                .copied()
                .find(|&id| self.get(id) == Some(&value))
        {
            self.entries.get_mut(id).users += 1;
            return id;
        }
        let id = self.entries.insert(Shared {
            value,
            fingerprint,
            users: 1,
        });
        if let Some(key) = fingerprint {
            self.buckets.entry(key).or_default().push(id);
        }
        id
    }

    fn release(&mut self, id: u32) {
        if id == NO_SLOT {
            return;
        }
        let item = self.entries.get_mut(id);
        item.users -= 1;
        if item.users == 0 {
            if let Some(key) = item.fingerprint
                && let Some(bucket) = self.buckets.get_mut(&key)
            {
                bucket.retain(|other| *other != id);
                if bucket.is_empty() {
                    self.buckets.remove(&key);
                }
            }
            self.entries.remove(id);
        }
    }

    fn get(&self, id: u32) -> Option<&Value> {
        self.entries.get(id).map(|entry| &entry.value)
    }
}

/// Identical non-grid styles share one copy. Only a generational index lives on each node.
#[derive(Debug, Default)]
pub(super) struct ResolvedStyles {
    owner: Weak<()>,
    fallback: Style,
    styles: Interned<Style>,
    scratch: Pool<Style>,
    popups: SparseSecondaryMap<NodeId, ConstrainedStyle>,
    calc_views: FxHashMap<u32, (NodeId, ViewportMetrics)>,
    reveals: SparseSecondaryMap<NodeId, Reveal>,
    split_leads: SparseSecondaryMap<NodeId, Style>,
}

#[derive(Debug)]
struct Reveal {
    key: (StyleId, [f32; 2], Option<bool>),
    start: [Option<f32>; 2],
    flex_allocation: Option<usize>,
    outer: Style,
}

#[derive(Debug)]
struct ConstrainedStyle {
    caps: Size<Option<f32>>,
    width: Option<f32>,
    style: Style,
}

impl ResolvedStyles {
    pub(super) fn remove_reveal(&mut self, node: NodeId) -> bool {
        !self.reveals.is_empty() && self.reveals.remove(node).is_some()
    }

    pub(super) fn sync_reveal(
        &mut self,
        node: NodeId,
        style: StyleId,
        reveal: [Option<f32>; 2],
        start: [Option<f32>; 2],
        parent_row: Option<bool>,
    ) -> bool {
        let factors = reveal.map(|factor| factor.unwrap_or(1.0));
        if factors == [1.0; 2] {
            return self.remove_reveal(node);
        }
        let key = (style, factors, parent_row);
        if self
            .reveals
            .get(node)
            .is_some_and(|reveal| reveal.key == key && reveal.start == start)
        {
            return false;
        }
        let mut outer = self.style(style).clone();
        let main_axis = parent_row.map(|row| usize::from(!row));
        let flex_allocation =
            main_axis.filter(|&axis| factors[axis] < 1.0 && outer.flex_grow > 0.0);
        let intrinsic_reveal = std::array::from_fn::<_, 2, _>(|axis| {
            factors[axis] < 1.0 && Some(axis) != flex_allocation
        });
        let zero = LengthPercentage::length(0.0);
        if intrinsic_reveal[0] {
            outer.size.width = Dimension::max_content();
            outer.min_size.width = LengthPercentageAuto::auto();
            outer.max_size.width = LengthPercentageAuto::auto();
            outer.padding.left = zero;
            outer.padding.right = zero;
            outer.border.left = zero;
            outer.border.right = zero;
        }
        if intrinsic_reveal[1] {
            outer.size.height = Dimension::max_content();
            outer.min_size.height = LengthPercentageAuto::auto();
            outer.max_size.height = LengthPercentageAuto::auto();
            outer.padding.top = zero;
            outer.padding.bottom = zero;
            outer.border.top = zero;
            outer.border.bottom = zero;
        }
        if factors[0] < 1.0 && outer.overflow.x == Overflow::Visible {
            outer.overflow.x = Overflow::Clip;
        }
        if factors[1] < 1.0 && outer.overflow.y == Overflow::Visible {
            outer.overflow.y = Overflow::Clip;
        }
        if main_axis.is_some_and(|axis| intrinsic_reveal[axis]) {
            outer.flex_basis = Dimension::auto();
            outer.flex_grow = 0.0;
            outer.flex_shrink = 0.0;
        }
        if intrinsic_reveal.contains(&true) {
            outer.aspect_ratio = None;
        }
        if !intrinsic_reveal[0]
            && let Some(lead) = self.split_leads.get(node)
        {
            outer.size.width = lead.size.width;
        }
        self.reveals.insert(
            node,
            Reveal {
                key,
                start,
                flex_allocation,
                outer,
            },
        );
        true
    }

    pub(super) fn sync_calc_view(&mut self, node: NodeId, has_calcs: bool, view: ViewportMetrics) {
        if has_calcs {
            self.calc_views.insert(calc::node_index(node), (node, view));
            self.popups.remove(node);
        } else if !self.calc_views.is_empty() {
            self.calc_views.remove(&calc::node_index(node));
        }
    }

    pub(super) fn calc(
        &self,
        calcs: &SparseSecondaryMap<NodeId, CalcLengths>,
        handle: CalcHandle,
        basis: f32,
    ) -> f32 {
        let Some((index, id, non_negative)) = calc::decode(handle) else {
            return 0.0;
        };
        let Some(&(node, viewport)) = self.calc_views.get(&index) else {
            return 0.0;
        };
        calcs.get(node).map_or(0.0, |calcs| {
            super::node::solver_length(calcs.resolve(id, viewport, basis), non_negative)
        })
    }

    pub(super) fn checkin(self) {
        let _ = STYLE_ARENAS.try_with(|arenas| arenas.borrow_mut().push(self));
    }

    pub(super) fn sync(
        &mut self,
        node: NodeId,
        old: StyleId,
        style: Style,
        repeated: bool,
    ) -> (StyleId, bool) {
        if self.get_style(old) == Some(&style) {
            return (old, false);
        }
        self.popups.remove(node);
        self.remove_reveal(node);
        (self.replace_style(old, style, repeated), true)
    }

    fn replace_style(&mut self, old: StyleId, style: Style, repeated: bool) -> StyleId {
        if let Some(id) = old.scratch() {
            *self.scratch.get_mut(id) = style;
            return old;
        }
        if repeated
            && self
                .styles
                .entries
                .get(old.0)
                .is_some_and(|style| style.users == 1)
        {
            // Shared styles still amortize interning across nodes. A repeatedly edited
            // unique style can reuse one slot for the rest of this node's lifetime.
            self.styles.release(old.0);
            return StyleId(self.scratch.insert(style) | SCRATCH_STYLE);
        }
        StyleId(self.styles.replace(old.0, style, |style| {
            (style.grid_template_rows.is_empty()
                && style.grid_template_columns.is_empty()
                && style.grid_auto_rows.is_empty()
                && style.grid_auto_columns.is_empty())
            .then(|| style_fingerprint(style))
        }))
    }

    fn release_style(&mut self, id: StyleId) {
        if let Some(id) = id.scratch() {
            self.scratch.remove(id);
        } else {
            self.styles.release(id.0);
        }
    }

    fn get_style(&self, id: StyleId) -> Option<&Style> {
        match id.scratch() {
            Some(id) => self.scratch.get(id),
            None => self.styles.get(id.0),
        }
    }

    pub(super) fn style(&self, id: StyleId) -> &Style {
        self.get_style(id).unwrap_or(&self.fallback)
    }

    // Split widths are probe-local writes into a retained, unshared style. Interned
    // authored styles remain the source when a lead loses its active scope.
    pub(super) fn sync_split_lead(&mut self, node: NodeId, id: StyleId, lead: bool, changed: bool) {
        if lead {
            if changed || !self.split_leads.contains_key(node) {
                self.split_leads.insert(node, self.style(id).clone());
                self.remove_reveal(node);
            }
        } else if !self.split_leads.is_empty() && self.split_leads.remove(node).is_some() {
            self.remove_reveal(node);
        }
    }

    pub(super) fn split_lead_style(&self, node: NodeId) -> Option<&Style> {
        self.split_leads.get(node)
    }

    pub(super) fn set_split_width(
        &mut self,
        node: NodeId,
        id: StyleId,
        width: Option<f32>,
    ) -> bool {
        let width = width.map_or_else(|| self.style(id).size.width, Dimension::length);
        let Some(lead) = self.split_leads.get_mut(node) else {
            return false;
        };
        if lead.size.width == width {
            return false;
        }
        lead.size.width = width;
        if let Some(reveal) = self.reveals.get_mut(node)
            && (reveal.key.1[0] == 1.0 || reveal.flex_allocation == Some(0))
        {
            reveal.outer.size.width = width;
        }
        true
    }

    fn solver_style(&self, node: NodeId, id: StyleId, root: NodeId) -> &Style {
        if node == root
            && let Some(style) = self.popup_style(node)
        {
            return style;
        }
        self.split_lead_style(node)
            .unwrap_or_else(|| self.style(id))
    }

    pub(super) fn prepare_popup(
        &mut self,
        node: NodeId,
        id: StyleId,
        caps: Option<Size<Option<f32>>>,
        width: Option<f32>,
        calcs: &SparseSecondaryMap<NodeId, CalcLengths>,
    ) -> bool {
        let caps = caps.unwrap_or(Size::NONE);
        if caps == Size::NONE && width.is_none() {
            return self.popups.remove(node).is_some();
        }
        let Some(base) = (match id.scratch() {
            Some(id) => self.scratch.get(id),
            None => self.styles.get(id.0),
        }) else {
            return self.popups.remove(node).is_some();
        };
        let limits = cap_sizes(base, caps, |handle, basis| self.calc(calcs, handle, basis));
        let Some(entry) = self.popups.entry(node) else {
            return false;
        };
        let entry = entry.or_insert_with(|| ConstrainedStyle {
            caps: Size::NONE,
            width: None,
            style: base.clone(),
        });
        if (entry.caps, entry.width) == (caps, width) {
            return false;
        }
        (entry.caps, entry.width) = (caps, width);
        let style = &mut entry.style;
        (style.min_size, style.max_size) = limits;
        style.size.width = base.size.width;
        if let Some(width) = width {
            style.min_size.width = length(width);
            style.max_size.width = length(width);
            style.size.width = length(width);
        }
        true
    }

    pub(super) fn popup_style(&self, node: NodeId) -> Option<&Style> {
        self.popups.get(node).map(|entry| &entry.style)
    }

    pub(super) fn update_overflow(
        &mut self,
        node: NodeId,
        id: StyleId,
        apply: impl FnOnce(&mut Style),
    ) -> StyleId {
        let mut style = self.style(id).clone();
        apply(&mut style);
        let overflow = (style.overflow, style.scrollbar_width);
        let popup = self.popups.remove(node);
        let next = self.replace_style(id, style, false);
        if let Some(mut popup) = popup {
            (popup.style.overflow, popup.style.scrollbar_width) = overflow;
            self.popups.insert(node, popup);
        }
        if let Some(lead) = self.split_leads.get_mut(node) {
            (lead.overflow, lead.scrollbar_width) = overflow;
        }
        if let Some(reveal) = self.reveals.get_mut(node) {
            reveal.key.0 = next;
            let factors = reveal.key.1;
            let revealed = |overflow, factor| {
                if factor < 1.0 && overflow == Overflow::Visible {
                    Overflow::Clip
                } else {
                    overflow
                }
            };
            reveal.outer.overflow.x = revealed(overflow.0.x, factors[0]);
            reveal.outer.overflow.y = revealed(overflow.0.y, factors[1]);
            reveal.outer.scrollbar_width = overflow.1;
        }
        next
    }
}

pub(super) fn cap_sizes(
    base: &Style,
    caps: Size<Option<f32>>,
    calc: impl Fn(CalcHandle, f32) -> f32,
) -> (Size<LengthPercentageAuto>, Size<LengthPercentageAuto>) {
    (
        base.min_size.zip_map(caps, |min, cap| {
            if min.is_auto() {
                min
            } else {
                constrain(min, cap, &calc)
            }
        }),
        base.max_size
            .zip_map(caps, |max, cap| constrain(max, cap, &calc)),
    )
}

fn constrain(
    authored: LengthPercentageAuto,
    cap: Option<f32>,
    calc: impl Fn(CalcHandle, f32) -> f32,
) -> LengthPercentageAuto {
    cap.map_or(authored, |cap| {
        let resolved = authored.resolve_to_option(cap, calc).unwrap_or(cap);
        LengthPercentageAuto::length(resolved.min(cap))
    })
}

fn style_fingerprint(style: &Style) -> u64 {
    let mut hash = FxHasher::default();
    let mut write = |value: CompactLength| {
        hash.write_usize(value.tag());
        if value.tag() == CompactLength::CALC_TAG {
            hash.write_u64(value.calc_value().to_bits());
        } else {
            hash.write_u32(value.value().to_bits());
        }
    };
    for value in [
        style.size.width.into_raw(),
        style.size.height.into_raw(),
        style.min_size.width.into_raw(),
        style.min_size.height.into_raw(),
        style.max_size.width.into_raw(),
        style.max_size.height.into_raw(),
        style.gap.width.into_raw(),
        style.border.left.into_raw(),
        style.flex_basis.into_raw(),
    ] {
        write(value);
    }
    for edges in [
        style.inset.map(LengthPercentageAuto::into_raw),
        style.margin.map(LengthPercentageAuto::into_raw),
        style.padding.map(LengthPercentage::into_raw),
    ] {
        for value in [edges.left, edges.right, edges.top, edges.bottom] {
            write(value);
        }
    }
    (
        style.display as u8,
        Direction::from_taffy(style.direction) as u8,
        style.position as u8,
        style.overflow.x as u8,
        style.overflow.y as u8,
        style.flex_direction as u8,
        style.flex_wrap as u8,
        style.flex_grow.to_bits(),
        style.flex_shrink.to_bits(),
        style.aspect_ratio.map(f32::to_bits),
    )
        .hash(&mut hash);
    hash.finish()
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum PostState {
    #[default]
    Clean,
    Dirty,
    ScrollChanged,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ScrollGeometry {
    overflow: ScrollableOverflow,
    scrollbar_size: Size<f32>,
}

impl From<Layout> for ScrollGeometry {
    fn from(layout: Layout) -> Self {
        Self {
            overflow: layout.scrollable_overflow_rect,
            scrollbar_size: layout.scrollbar_size,
        }
    }
}

bitflags::bitflags! {
    #[derive(Debug, Default, Clone, Copy)]
    pub(super) struct LayoutFlags: u8 {
        const PARENT_WIDTH = 1;
        const PARENT_HEIGHT = 2;
        const BASELINE = 4;
        const STYLE_EDITED = 8;
        const PROBES_DISCARDED = 16;
        const LEAF_PROBES = 32;
        const EXITING = 64;
        const HIDDEN = 128;
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct LayoutNode {
    pub(super) style: StyleId,
    pub(super) cache_id: u32,
    pub(super) direction: Option<Direction>,
    pub(super) authored_direction: super::LayoutDirection,
    pub(super) parent: Option<NodeId>,
    pub(super) measured: Layout,
    pub(super) post: PostState,
    pub(super) contents: bool,
    pub(super) flags: LayoutFlags,
}

impl Default for LayoutNode {
    fn default() -> Self {
        Self {
            style: StyleId::default(),
            cache_id: NO_SLOT,
            direction: None,
            authored_direction: super::LayoutDirection::Inherit,
            parent: None,
            measured: Layout::default(),
            post: PostState::default(),
            contents: false,
            flags: LayoutFlags::empty(),
        }
    }
}

impl LayoutNode {
    pub(super) fn queue_post(&mut self, id: NodeId, changed: &mut Vec<NodeId>) {
        if self.post == PostState::Clean {
            self.post = PostState::Dirty;
            changed.push(id);
        }
    }

    pub(super) fn reads_parent(&mut self, style: &Style) {
        let depends = |length: CompactLength| length.uses_percentage() || length.has_calc();
        let width = [
            style.size.width.into_raw(),
            style.min_size.width.into_raw(),
            style.max_size.width.into_raw(),
        ];
        let height = [
            style.size.height.into_raw(),
            style.min_size.height.into_raw(),
            style.max_size.height.into_raw(),
        ];
        let padding = style.padding.map(LengthPercentage::into_raw);
        let border = style.border.map(LengthPercentage::into_raw);
        // Edge percentages, including block-axis padding, use the inline basis.
        let width = width
            .into_iter()
            .chain([
                padding.left,
                padding.right,
                padding.top,
                padding.bottom,
                border.left,
                border.right,
                border.top,
                border.bottom,
            ])
            .any(depends);
        self.flags.set(LayoutFlags::PARENT_WIDTH, width);
        self.flags
            .set(LayoutFlags::PARENT_HEIGHT, height.into_iter().any(depends));
    }

    fn cache_input(&self, mut input: LayoutInput, reveal: bool) -> LayoutInput {
        // A reveal may discard a known dimension and resolve a flex basis against
        // the parent before reusing the original available space.
        if reveal {
            return input;
        }
        if !self.flags.contains(LayoutFlags::PARENT_WIDTH) {
            input.parent_size.width = None;
        }
        if !self.flags.contains(LayoutFlags::PARENT_HEIGHT) {
            input.parent_size.height = None;
        }
        normalize_available(input)
    }
}

#[derive(Debug, PartialEq)]
struct LeafResult {
    input: LayoutInput,
    size: Size<f32>,
    overflow: ScrollableOverflow,
}

impl LeafResult {
    fn fingerprint(&self) -> u64 {
        let input = self.input;
        let rect = self.overflow.rect();
        let reversed = self.overflow.is_reversed();
        FxBuildHasher.hash_one((
            [input.known_dimensions.width, input.known_dimensions.height]
                .map(|dim| dim.map(f32::to_bits)),
            [input.parent_size.width, input.parent_size.height].map(|dim| dim.map(f32::to_bits)),
            [input.available_space.width, input.available_space.height].map(space_key),
            input.sizing_mode as u8,
            [
                self.size.width,
                self.size.height,
                rect.left,
                rect.right,
                rect.top,
                rect.bottom,
            ]
            .map(f32::to_bits),
            [reversed.x, reversed.y],
        ))
    }
}

#[derive(Debug)]
struct FixedResults([u32; 2]);

impl Default for FixedResults {
    fn default() -> Self {
        Self([NO_SLOT; 2])
    }
}

/// Fixed boxes retain a size probe and the final result, including measured overflow, without
/// Taffy's nine intrinsic probe slots. Equal results share storage after each leaf is measured.
#[derive(Debug, Default)]
pub(super) struct LayoutCaches {
    fixed: SecondaryMap<NodeId, FixedResults>,
    results: Interned<LeafResult>,
    entries: Pool<LayoutCache>,
    details: SparseSecondaryMap<NodeId, DetailedLayoutInfo>,
    pub(super) contained: SparseSecondaryMap<NodeId, LayoutInput>,
}

impl LayoutCaches {
    pub(super) fn release_heap_columns(
        self,
        record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    ) {
        release_column(record, "layout.caches.entries", self.entries);
        release_column(record, "layout.caches.fixed", self.fixed);
        release_column(record, "layout.caches.fixed_results", self.results.entries);
        release_column(record, "layout.caches.fixed_buckets", self.results.buckets);
        release_column(record, "layout.caches.grid_details", self.details);
        release_column(record, "layout.caches.boundaries", self.contained);
    }

    pub(super) fn clear(&mut self, id: NodeId, node: &mut LayoutNode) {
        self.remove_fixed(id);
        self.entries.clear(&mut node.cache_id);
        node.flags
            .remove(LayoutFlags::PROBES_DISCARDED | LayoutFlags::LEAF_PROBES);
    }

    pub(super) fn remove(&mut self, id: NodeId, node: &mut LayoutNode) {
        self.clear(id, node);
        self.details.remove(id);
        self.contained.remove(id);
    }

    fn remove_fixed(&mut self, id: NodeId) {
        if let Some(FixedResults(keys)) = self.fixed.remove(id) {
            for key in keys {
                self.results.release(key);
            }
        }
    }

    fn fixed_slot(mode: RunMode) -> Option<usize> {
        match mode {
            RunMode::ComputeSize => Some(0),
            RunMode::PerformLayout => Some(1),
            RunMode::PerformHiddenLayout => None,
        }
    }

    fn get_fixed(&self, id: NodeId, input: LayoutInput) -> Option<LayoutOutput> {
        let slot = Self::fixed_slot(input.run_mode)?;
        let result = self.results.get(self.fixed.get(id)?.0[slot])?;
        (result.input == input).then(|| LayoutOutput::from_sizes(result.size, result.overflow))
    }

    fn store_fixed(&mut self, id: NodeId, input: LayoutInput, output: &LayoutOutput) {
        let Some(index) = Self::fixed_slot(input.run_mode) else {
            return;
        };
        let Some(entry) = self.fixed.entry(id) else {
            return;
        };
        let slot = &mut entry.or_default().0[index];
        let result = LeafResult {
            input,
            size: output.size,
            overflow: output.scrollable_overflow_rect,
        };
        *slot = self
            .results
            .replace(*slot, result, |result| Some(result.fingerprint()));
    }

    pub(super) fn measures_as_before(
        &self,
        node: &LayoutNode,
        measure: impl FnMut(LayoutInput) -> LayoutOutput,
    ) -> bool {
        node.flags.contains(LayoutFlags::LEAF_PROBES)
            && !node.flags.contains(LayoutFlags::PROBES_DISCARDED)
            && self.entries.measures_as_before(node.cache_id, measure)
    }
}

/// Slot-indexed mirror with bounded capacity growth. Scratch layouts can contain just
/// part of the tree, so each populated row keeps its owner for membership and iteration.
#[derive(Debug, Default)]
pub(super) struct LayoutNodes(DenseColumn<(NodeId, LayoutNode)>);

impl LayoutNodes {
    pub(super) fn insert(&mut self, id: NodeId, value: LayoutNode) {
        self.0.insert_with_fill(id, (id, value), Default::default());
    }

    pub(super) fn get(&self, id: NodeId) -> Option<&LayoutNode> {
        let (owner, row) = self.0.get(id)?;
        (*owner == id).then_some(row)
    }

    pub(super) fn get_mut(&mut self, id: NodeId) -> Option<&mut LayoutNode> {
        let (owner, row) = self.0.get_mut(id)?;
        (*owner == id).then_some(row)
    }

    pub(super) fn remove(&mut self, id: NodeId) -> Option<LayoutNode> {
        let row = self.0.get_mut(id)?;
        (row.0 == id).then(|| std::mem::take(row).1)
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = (NodeId, &mut LayoutNode)> {
        self.0
            .iter_mut()
            .filter_map(|(id, row)| (!id.is_null()).then_some((*id, row)))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn keys(&self) -> impl Iterator<Item = NodeId> {
        self.0.iter().map(|(id, _)| *id).filter(|id| !id.is_null())
    }
}

impl Index<NodeId> for LayoutNodes {
    type Output = LayoutNode;

    fn index(&self, id: NodeId) -> &LayoutNode {
        let (owner, row) = &self.0[id];
        assert_eq!(
            *owner, id,
            "layout node must belong to the current occupant"
        );
        row
    }
}

impl IndexMut<NodeId> for LayoutNodes {
    fn index_mut(&mut self, id: NodeId) -> &mut LayoutNode {
        let (owner, row) = &mut self.0[id];
        assert_eq!(
            *owner, id,
            "layout node must belong to the current occupant"
        );
        row
    }
}

pub(super) type Children = SparseSecondaryMap<NodeId, SmallVec<[NodeId; 4]>>;
type GutterChanges = FxHashMap<NodeId, [bool; 2]>;
type Measure<'a> =
    dyn FnMut(LayoutInput, NodeId, &Style, &dyn Fn(CalcHandle, f32) -> f32) -> LayoutOutput + 'a;

#[derive(Debug, PartialEq)]
pub(super) struct RevealBox {
    pub(super) size: Size<f32>,
    padding: Edges<f32>,
    border: Edges<f32>,
}

pub(super) fn children_of(children: &Children, node: NodeId) -> &[NodeId] {
    children.get(node).map_or(&[], SmallVec::as_slice)
}

pub(super) fn solver_children<'a>(
    children: &'a Children,
    flattened: &'a Children,
    node: NodeId,
) -> &'a [NodeId] {
    if !flattened.is_empty()
        && let Some(children) = flattened.get(node)
    {
        return children;
    }
    children_of(children, node)
}

pub(super) fn gutters(layout: Layout) -> [bool; 2] {
    [
        layout.scrollbar_size.height > 0.0,
        layout.scrollbar_size.width > 0.0,
    ]
}

fn auto_gutters(layout: Layout, axes: [bool; 2]) -> [bool; 2] {
    let active = gutters(layout);
    let overflow = layout.scrollable_overflow_rect;
    let rect = overflow.rect();
    let reversed = overflow.is_reversed();
    let fit = [
        if reversed.x {
            rect.right - rect.left
        } else {
            rect.right
        } - (layout.size.width
            - layout.scrollbar_size.width
            - layout.border.left
            - layout.border.right),
        if reversed.y {
            rect.bottom - rect.top
        } else {
            rect.bottom
        } - (layout.size.height
            - layout.scrollbar_size.height
            - layout.border.top
            - layout.border.bottom),
    ];
    std::array::from_fn(|axis| axes[axis] && (fit[axis] > 0.0 || active[axis] && fit[axis] >= -1.0))
}

fn extend_scroll_content(layout: &mut Layout, extent: [f32; 2], axes: [bool; 2]) {
    let overflow = layout.scrollable_overflow_rect;
    let reversed = overflow.is_reversed();
    let mut rect = overflow.rect();
    let client = layout.size - layout.scrollbar_size - layout.border.sum_axes();
    let [width, height] = extent.map(|extent| solver_length(extent, true));
    if axes[0] && width > 0.0 {
        if reversed.x {
            rect.left = rect.left.min(client.width - width - layout.padding.left);
            rect.right = rect.right.max(client.width);
        } else {
            rect.right = rect.right.max(width + layout.padding.right);
        }
    }
    if axes[1] && height > 0.0 {
        if reversed.y {
            rect.top = rect.top.min(client.height - height - layout.padding.top);
            rect.bottom = rect.bottom.max(client.height);
        } else {
            rect.bottom = rect.bottom.max(height + layout.padding.bottom);
        }
    }
    layout.scrollable_overflow_rect = ScrollableOverflow::new(rect, reversed);
}

pub(super) struct Solve<'a> {
    pub(super) nodes: &'a mut LayoutNodes,
    pub(super) children: &'a Children,
    pub(super) flattened: &'a Children,
    pub(super) styles: &'a mut ResolvedStyles,
    pub(super) root: NodeId,
    pub(super) split: &'a mut SplitState,
    pub(super) queries: &'a mut ContainerQueries,
    pub(super) relative: &'a mut FxHashMap<NodeId, UnitFlags>,
    pub(super) viewport: ViewportMetrics,
    pub(super) root_sizing: &'a SparseSecondaryMap<NodeId, RootSizing>,
    pub(super) active_split_frame: Option<SplitFrame>,
    pub(super) kinds: &'a KindColumn,
    pub(super) flags: &'a SecondaryMap<NodeId, NodeFlags>,
    pub(super) authored: &'a StyleColumns,
    pub(super) active_axes: [bool; 2],
    pub(super) active_cell: Option<[&'static [super::TrackSize]; 2]>,
    pub(super) active_grid_auto_fit: bool,
    pub(super) layout_calcs: &'a SparseSecondaryMap<NodeId, CalcLengths>,
    pub(super) natural_node: Option<NodeId>,
    pub(super) natural_boxes: &'a mut SparseSecondaryMap<NodeId, RevealBox>,
    pub(super) query_paddings: smallvec::SmallVec<[(NodeId, taffy::Rect<f32>); 4]>,
    pub(super) caches: &'a mut LayoutCaches,
    pub(super) changed: &'a mut Vec<NodeId>,
    pub(super) scroll_modes: &'a SparseSecondaryMap<NodeId, ScrollMode>,
    pub(super) scroll_content_extents: &'a SparseSecondaryMap<NodeId, [f32; 2]>,
    pub(super) gutter_changes: Option<&'a mut GutterChanges>,
    pub(super) measure: &'a mut Measure<'a>,
    pub(super) baselines: bool,
    pub(super) a11y_changes: &'a mut A11yChanges,
    pub(super) overlay_scroll_geometry: Option<&'a mut FxHashMap<NodeId, ScrollGeometry>>,
    pub(super) work: LayoutWork,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LayoutRequest {
    id: TaffyId,
    input: LayoutInput,
    axes: [bool; 2],
    grid_auto_fit: bool,
    natural_node: Option<NodeId>,
    split: Option<SplitFrame>,
}

type CompletedRequests = FxHashMap<TaffyId, SmallVec<[(LayoutRequest, LayoutOutput); 1]>>;

#[derive(Default)]
pub(super) struct LayoutWork {
    depth: u8,
    deferred: Option<LayoutRequest>,
    completed: CompletedRequests,
}

pub(super) fn taffy_id(id: NodeId) -> TaffyId {
    TaffyId::from(id.data().as_ffi())
}

fn node_id(id: TaffyId) -> NodeId {
    NodeId::from(KeyData::from_ffi(id.into()))
}

impl Solve<'_> {
    fn layout_request(&self, id: TaffyId, input: LayoutInput) -> LayoutRequest {
        LayoutRequest {
            id,
            input,
            axes: self.active_axes,
            grid_auto_fit: self.active_grid_auto_fit,
            natural_node: self.natural_node,
            split: self.active_split_frame,
        }
    }

    fn solve_segments(&mut self, initial: LayoutRequest) -> LayoutOutput {
        // Taffy's callbacks are synchronous. When a segment runs out of native
        // stack, unwind it, solve the exact child request, and replay the segment
        // with that answer. The retained caches still serve completed inner calls.
        let mut parents = Vec::new();
        let mut request = initial;
        loop {
            self.active_axes = request.axes;
            self.active_grid_auto_fit = request.grid_auto_fit;
            self.natural_node = request.natural_node;
            self.active_split_frame = request.split;
            self.work.depth = 1;
            let output = self.compute_node(request.id, node_id(request.id), request.input);
            self.work.depth = 0;
            if let Some(child) = self.work.deferred.take() {
                parents.push((request, std::mem::take(&mut self.work.completed)));
                request = child;
            } else if let Some((parent, completed)) = parents.pop() {
                self.work.completed = completed;
                self.work
                    .completed
                    .entry(request.id)
                    .or_default()
                    .push((request, output));
                request = parent;
            } else {
                self.work.completed = CompletedRequests::default();
                return output;
            }
        }
    }

    fn children(&self, id: TaffyId) -> &[NodeId] {
        solver_children(self.children, self.flattened, node_id(id))
    }

    fn style(&self, id: NodeId) -> &Style {
        self.styles
            .solver_style(id, self.nodes[id].style, self.root)
    }

    fn box_parent(&self, node: NodeId) -> Option<NodeId> {
        successors(self.nodes[node].parent, |&id| self.nodes[id].parent)
            .find(|&id| !self.nodes[id].contents)
    }

    fn outer_style(&self, id: NodeId) -> &Style {
        self.styles
            .reveals
            .get(id)
            .map_or_else(|| self.style(id), |reveal| &reveal.outer)
    }

    fn container_style(&self, id: NodeId) -> &Style {
        if self.natural_node == Some(id) {
            self.style(id)
        } else {
            self.outer_style(id)
        }
    }

    fn pre_resolve_direct_split_lead_children(&mut self, node: NodeId) {
        if self.split.is_empty()
            || !self
                .split
                .flags(node, &self.nodes[node])
                .contains(LayoutNodeFlags::HAS_DIRECT_SPLIT_LEAD)
        {
            return;
        }
        let frame = self.active_split_frame;
        let style = self.container_style(node);
        let row = style.display == TaffyDisplay::Flex && super::horizontal(style.flex_direction);
        let calc = |handle, basis| self.styles.calc(self.layout_calcs, handle, basis);
        let gap = if row {
            style.gap.width.resolve_or_zero(Some(0.0), calc)
        } else {
            0.0
        };
        let mut prefix = 0.0;
        let mut preceding = 0;
        for &child in solver_children(self.children, self.flattened, node) {
            let style = self.outer_style(child);
            if style.display == TaffyDisplay::None || style.position.is_out_of_flow() {
                continue;
            }
            let calc = |handle, basis| self.styles.calc(self.layout_calcs, handle, basis);
            if self.split.is_lead(child) {
                let width = frame.map(|active| {
                    let offset = prefix + preceding as f32 * gap + active.margin_start(style, calc);
                    active.frame.resolve_lead_width(offset)
                });
                if self
                    .styles
                    .set_split_width(child, self.nodes[child].style, width)
                {
                    self.caches.clear(child, &mut self.nodes[child]);
                }
                if row && frame.is_some() {
                    break;
                }
            } else if row && frame.is_some() {
                prefix += fixed_outer_width(style, calc);
                preceding += 1;
            }
        }
    }

    fn project_query_style(&mut self, node: NodeId) -> bool {
        let entry = self.nodes[node];
        let parent = self
            .box_parent(node)
            .map(|id| {
                self.authored.parent_placement(
                    id,
                    self.nodes[id].direction.unwrap_or_default(),
                    self.queries.value(id),
                )
            })
            .unwrap_or_default();
        let direction = entry.direction.unwrap_or_default();
        let (mut style, mut units) = self.authored.to_taffy(
            node,
            direction,
            self.viewport,
            gutters(entry.measured),
            parent,
            self.queries.value(node),
        );
        if let Some(&sizing) = self.root_sizing.get(node) {
            units |= sizing.apply(
                &mut style,
                self.viewport,
                entry.parent.is_some(),
                |handle, basis| self.resolve_calc_value(handle, basis),
            );
        }
        let hidden = style.display == TaffyDisplay::None;
        self.split.set_sizing_lead(
            self.nodes,
            node,
            self.authored.axis_sizing(node, self.queries.value(node))[0]
                == Some(AxisSizing::SplitLead),
        );
        let before = self.split.contribution(node, &entry);
        let row = &mut self.nodes[node];
        row.flags.set(LayoutFlags::HIDDEN, hidden);
        let after = self.split.contribution(node, row);
        self.split
            .update_parents(self.nodes, entry.parent, before, after);
        let row = &mut self.nodes[node];
        row.reads_parent(&style);
        let (id, changed) = self.styles.sync(node, row.style, style, true);
        row.style = id;
        self.styles
            .sync_split_lead(node, id, self.split.is_lead(node), changed);
        units |= self.relative.get(&node).copied().unwrap_or_default()
            & (UnitFlags::TEXT_REM | UnitFlags::TEXT_VIEWPORT);
        if units.is_empty() {
            self.relative.remove(&node);
        } else {
            self.relative.insert(node, units);
        }
        changed
    }

    fn evaluate_container_queries(&mut self, host: NodeId, size: [Option<f32>; 2]) -> bool {
        self.queries.evaluate(host, size, self.nodes);
        let mut updates = std::mem::take(&mut self.queries.updates);
        let mut changed = false;
        for node in updates.drain(..) {
            changed = true;
            self.project_query_style(node);
            for &child in solver_children(self.children, self.flattened, node) {
                if self.authored.axis_sizing(child, self.queries.value(child)) != [None; 2]
                    && self.project_query_style(child)
                {
                    self.caches.clear(child, &mut self.nodes[child]);
                }
            }
            let mut next = Some(node);
            while let Some(current) = next {
                let entry = &mut self.nodes[current];
                self.caches.contained.remove(current);
                self.caches.clear(current, entry);
                next = (current != host).then_some(entry.parent).flatten();
            }
        }
        self.queries.updates = updates;
        changed
    }

    fn parent_supplies(&self, node: NodeId, parent: Option<NodeId>) -> [bool; 2] {
        let Some(parent) = parent else {
            return self.active_axes;
        };
        let style = self.container_style(parent);
        let mut axes = self.active_axes;
        if style.display == TaffyDisplay::Flex && style.flex_wrap != FlexWrap::NoWrap {
            axes[usize::from(super::horizontal(style.flex_direction))] = false;
        }
        if self.flags[parent].topology == Some(ContainerTopology::Grid) {
            axes = super::grid::supplied_axes(
                self.authored,
                parent,
                node,
                axes,
                self.active_grid_auto_fit,
            );
        }
        axes
    }

    fn resolve_axis_dimensions(
        &self,
        node: NodeId,
        style: &Style,
        constraints: &BorderBoxConstraints,
        input: &mut LayoutInput,
    ) -> ([bool; 2], [bool; 2], [bool; 2]) {
        let sizing = self.authored.axis_sizing(node, self.queries.value(node));
        let parent = self.box_parent(node);
        let parent_axes = self.parent_supplies(node, parent);
        let main = parent
            .filter(|&parent| self.container_style(parent).display == TaffyDisplay::Flex)
            .map(|parent| {
                usize::from(!super::horizontal(
                    self.container_style(parent).flex_direction,
                ))
            });
        let size = [style.size.width, style.size.height];
        let known = [input.known_dimensions.width, input.known_dimensions.height];
        let definite = [
            input.known_dimensions_are_definite.width,
            input.known_dimensions_are_definite.height,
        ];
        let available = [input.available_space.width, input.available_space.height]
            .map(AvailableSpace::into_option);
        let mut axes = std::array::from_fn(|axis| {
            let percent = size[axis].into_raw().uses_percentage()
                || size[axis].into_raw().has_calc()
                || [style.min_size.width, style.min_size.height][axis]
                    .into_raw()
                    .uses_percentage()
                || [style.max_size.width, style.max_size.height][axis]
                    .into_raw()
                    .uses_percentage();
            let pending_fraction = main == Some(axis)
                && style.flex_grow > 0.0
                && !style.flex_basis.is_auto()
                && known[axis].is_none();
            let supplied = parent_axes[axis]
                && (known[axis].is_some() || parent.is_none() && available[axis].is_some());
            if pending_fraction {
                return false;
            }
            if let Some(sizing) = sizing[axis] {
                if sizing.is_fractional() && parent.is_none() && supplied && known[axis].is_none() {
                    let resolved = constraints.dimension(axis, None, available[axis]);
                    if axis == 0 {
                        input.known_dimensions.width = resolved;
                    } else {
                        input.known_dimensions.height = resolved;
                    }
                }
                (constraints.preferred[axis].is_some()
                    && sizing.is_extrinsic(parent_axes[axis], |_| percent))
                    || sizing.is_fractional() && supplied
                    || sizing == AxisSizing::Auto
                        && supplied
                        && definite[axis]
                        && known[axis].is_some()
            } else {
                constraints.preferred[axis].is_some() && (!percent || parent_axes[axis])
                    || known[axis].is_some() && definite[axis]
            }
        });
        let derived = self
            .authored
            .layout_aspect_ratio(node)
            .map_or([false; 2], |ratio| {
                let auto = std::array::from_fn(|axis| {
                    sizing[axis].map_or(size[axis].is_auto(), |sizing| sizing == AxisSizing::Auto)
                });
                constraints.lock_aspect_ratio(ratio, auto, axes, input)
            });
        axes = std::array::from_fn(|axis| axes[axis] || derived[axis]);
        (axes, parent_axes, derived)
    }

    fn hide_branch(&mut self, root: TaffyId) -> LayoutOutput {
        let mut pending = SmallVec::<[TaffyId; 16]>::new();
        pending.push(root);
        while let Some(id) = pending.pop() {
            let node = node_id(id);
            if self.nodes[node].flags.contains(LayoutFlags::EXITING) {
                continue;
            }
            self.natural_boxes.remove(node);
            self.cache_clear(id);
            self.set_unrounded_layout(id, &Layout::with_order(0));
            pending.extend(self.children(id).iter().copied().map(taffy_id));
        }
        LayoutOutput::HIDDEN
    }

    fn layout_node(&mut self, id: TaffyId, node: NodeId, input: LayoutInput) -> LayoutOutput {
        let display = self.style(node).display;
        let contents = self.nodes[node].contents;
        if display != TaffyDisplay::None {
            self.pre_resolve_direct_split_lead_children(node);
        }
        let mut result = match (display, self.child_count(id) > 0) {
            (TaffyDisplay::None, _) => self.hide_branch(id),
            (TaffyDisplay::Flex, true) => self.layout_flex(id, node, input),
            (TaffyDisplay::Grid, true) => {
                let children = self.children(id);
                let participates = |child| {
                    let style = self.outer_style(child);
                    style.display != TaffyDisplay::None
                        && !self.nodes[child].flags.contains(LayoutFlags::EXITING)
                        && !style.position.is_out_of_flow()
                };
                let count = children
                    .iter()
                    .filter(|&&child| participates(child))
                    .count();
                let auto_fits = self.flags[node].topology == Some(ContainerTopology::Grid)
                    && super::grid::auto_placement_fits(self.container_style(node), count)
                    && children
                        .iter()
                        .copied()
                        .filter(|&child| participates(child))
                        .all(|child| {
                            let child = self.outer_style(child);
                            child.grid_column == Default::default()
                                && child.grid_row == Default::default()
                        });
                self.active_grid_auto_fit = auto_fits;
                compute_grid_layout(self, id, input)
            }
            (_, false) if contents => LayoutOutput::HIDDEN,
            _ => {
                let (resolved, calcs) = (&*self.styles, self.layout_calcs);
                let style = resolved.solver_style(node, self.nodes[node].style, self.root);
                (self.measure)(input, node, style, &|handle, basis| {
                    resolved.calc(calcs, handle, basis)
                })
            }
        };
        sanitize_output(&mut result);
        if input.run_mode == RunMode::PerformLayout && self.work.deferred.is_none() {
            compute_oof_layout(self, id, &mut result);
            sanitize_output(&mut result);
        }
        result
    }

    fn layout_flex(&mut self, id: TaffyId, node: NodeId, mut input: LayoutInput) -> LayoutOutput {
        let style = self.container_style(node);
        let column = !super::horizontal(style.flex_direction);
        let calc = |handle, basis| self.resolve_calc_value(handle, basis);
        if column && input.known_dimensions.width.is_none() {
            // The minimum may widen an auto column beyond the incoming space. Measure
            // wrapped children against that width before calculating the column's height.
            let min = style
                .min_size
                .width
                .maybe_resolve(input.parent_size.width, calc);
            if let (Some(width), Some(min)) = (input.available_space.width.into_option(), min) {
                input.available_space.width = AvailableSpace::Definite(width.max(min));
            }
        }
        let (main, known, available) = if column {
            (
                style.size.height,
                input.known_dimensions.height,
                &mut input.available_space.height,
            )
        } else {
            (
                style.size.width,
                input.known_dimensions.width,
                &mut input.available_space.width,
            )
        };
        if known.is_none()
            && main.is_auto()
            && available.is_definite()
            && style.flex_wrap == FlexWrap::NoWrap
            && self.children(id).iter().any(|&child| {
                let style = self.outer_style(child);
                style.display != TaffyDisplay::None
                    && !style.position.is_out_of_flow()
                    && style.flex_grow > 0.0
                    && style.flex_basis.into_option().is_some()
            })
        {
            // A soft limit does not supply free space to an auto-sized container.
            // The intrinsic algorithm accounts for content contributions above a grow item's basis.
            *available = AvailableSpace::MaxContent;
        }
        compute_flexbox_layout(self, id, input)
    }

    fn layout_reveal(&mut self, id: TaffyId, node: NodeId, mut input: LayoutInput) -> LayoutOutput {
        let Reveal {
            key,
            start,
            flex_allocation,
            ..
        } = self.styles.reveals[node];
        let run_mode = input.run_mode;
        let (_, mut factors, parent_row) = key;
        if let Some(axis) = flex_allocation
            && run_mode == RunMode::ComputeSize
        {
            factors[axis] = 1.0;
        }
        let [width, height] = factors;
        if width < 1.0 && flex_allocation != Some(0) {
            input.known_dimensions.width = None;
        }
        if height < 1.0 && flex_allocation != Some(1) {
            input.known_dimensions.height = None;
        }
        if let Some(row) = parent_row.filter(|_| flex_allocation.is_none()) {
            let style = self.style(node);
            let calc = |handle, basis| self.resolve_calc_value(handle, basis);
            if row && width < 1.0 {
                input.known_dimensions.width = style
                    .flex_basis
                    .maybe_resolve(input.parent_size.width, calc);
            } else if !row && height < 1.0 {
                input.known_dimensions.height = style
                    .flex_basis
                    .maybe_resolve(input.parent_size.height, calc);
            }
        }
        input.sizing_mode = SizingMode::InherentSize;
        let previous = self.natural_node.replace(node);
        let mut result = self.layout_node(id, node, input);
        self.natural_node = previous;
        if run_mode == RunMode::PerformLayout && self.work.deferred.is_none() {
            let style = self.style(node);
            let calc = |handle, basis| self.resolve_calc_value(handle, basis);
            let padding = style.padding.resolve_or_zero(input.parent_size.width, calc);
            let border = style.border.resolve_or_zero(input.parent_size.width, calc);
            let natural = RevealBox {
                size: result.size,
                padding,
                border,
            };
            if self.natural_boxes.get(node) != Some(&natural) {
                self.natural_boxes.insert(node, natural);
                self.nodes[node].queue_post(node, self.changed);
            }
        }
        let extent = |natural: f32, factor, start: Option<f32>| {
            start.map_or(natural * factor, |start| start + (natural - start) * factor)
        };
        result.size.width = extent(result.size.width, width, start[0]);
        result.size.height = extent(result.size.height, height, start[1]);
        result.baselines.first = result
            .baselines
            .first
            .map(|baseline| baseline.min(result.size.height));
        result
    }

    /// Reuses the parent's constraints and placement instead of treating a contained node as
    /// a viewport root. Only its internal geometry and scroll extent can change.
    pub(super) fn compute_contained(&mut self, node: NodeId, input: LayoutInput) -> bool {
        let id = taffy_id(node);
        let output = self.compute_child_layout(id, input);
        let old = self.nodes[node].measured;
        let style = self.outer_style(node);
        let overflow = |layout: Layout| {
            if style.contain.contains_scrollable_overflow()
                || style.overflow.x.is_scroll_container()
                || style.overflow.y.is_scroll_container()
            {
                return [0.0; 4];
            }
            let rect = layout.scrollable_overflow_rect.rect();
            let x = style.overflow.x == Overflow::Visible;
            let y = style.overflow.y == Overflow::Visible;
            [
                if x {
                    (rect.left + layout.border.left).min(0.0)
                } else {
                    0.0
                },
                if x {
                    (rect.right + layout.border.left).max(layout.size.width)
                } else {
                    0.0
                },
                if y {
                    (rect.top + layout.border.top).min(0.0)
                } else {
                    0.0
                },
                if y {
                    (rect.bottom + layout.border.top).max(layout.size.height)
                } else {
                    0.0
                },
            ]
        };
        let layout = Layout {
            scrollable_overflow_rect: output.scrollable_overflow_rect,
            ..old
        };
        let parent_affected = output.size != old.size
            || !output.oof_candidates.is_empty()
            || overflow(old) != overflow(layout);
        self.set_unrounded_layout(id, &layout);
        parent_affected
    }

    fn is_boundary(&self, node: NodeId, input: LayoutInput) -> bool {
        if self.split.contains(node) {
            return false;
        }
        let Some(parent) = self.box_parent(node) else {
            return false;
        };
        let style = self.outer_style(node);
        if style.contain == Contain::LAYOUT {
            return true;
        }
        if self.baselines
            || self.flags[node].auto_scroll_axes().contains(&true)
            || !self.reveals_absent(node)
            || !fixed_size(style)
            || input.known_dimensions.width.is_none()
            || input.known_dimensions.height.is_none()
        {
            return false;
        }
        style.position.is_out_of_flow()
            || self.flags[parent].display() == Display::Flex
                && style.flex_shrink == 0.0
                && style.flex_grow == 0.0
                && style.flex_basis.is_auto()
    }

    fn reveals_absent(&self, node: NodeId) -> bool {
        self.styles.reveals.is_empty() || !self.styles.reveals.contains_key(node)
    }

    fn fixed_box(&self, node: NodeId) -> bool {
        if !matches!(self.kinds[node], NodeKind::Box)
            || self.children.contains_key(node)
            || self.nodes[node].contents
        {
            return false;
        }
        let style = self.style(node);
        matches!(style.display, TaffyDisplay::Flex | TaffyDisplay::Grid) && fixed_size(style)
    }
}

fn fixed_size(style: &Style) -> bool {
    [style.size.width, style.size.height]
        .into_iter()
        .all(|dim| dim.into_option().is_some_and(f32::is_finite))
}

impl TraversePartialTree for Solve<'_> {
    type ChildIter<'a>
        = std::iter::Map<std::iter::Copied<std::slice::Iter<'a, NodeId>>, fn(NodeId) -> TaffyId>
    where
        Self: 'a;

    fn child_ids(&self, id: TaffyId) -> Self::ChildIter<'_> {
        self.children(id).iter().copied().map(taffy_id)
    }

    fn child_count(&self, id: TaffyId) -> usize {
        self.children(id).len()
    }

    fn get_child_id(&self, id: TaffyId, index: usize) -> TaffyId {
        taffy_id(self.children(id)[index])
    }
}

impl LayoutPartialTree for Solve<'_> {
    type CustomIdent = String;
    type CoreContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_core_container_style(&self, id: TaffyId) -> &Style {
        self.container_style(node_id(id))
    }

    fn resolve_calc_value(&self, handle: CalcHandle, basis: f32) -> f32 {
        self.styles.calc(self.layout_calcs, handle, basis)
    }

    fn set_unrounded_layout(&mut self, id: TaffyId, layout: &Layout) {
        if self.work.deferred.is_some() {
            return;
        }
        let id = node_id(id);
        if self.nodes[id].contents || self.nodes[id].flags.contains(LayoutFlags::EXITING) {
            return;
        }
        let mut layout = *layout;
        layout.location = layout.location.map(|value| solver_length(value, false));
        layout.size = layout.size.map(|value| solver_length(value, true));
        layout.scrollable_overflow_rect = sanitize_overflow(layout.scrollable_overflow_rect);
        if layout.size != Size::ZERO
            && let Some(&extent) = self.scroll_content_extents.get(id)
        {
            extend_scroll_content(&mut layout, extent, self.flags[id].scroll_axes());
        }
        let axes = self.flags[id].auto_scroll_axes();
        if let Some(changes) = self.gutter_changes.as_deref_mut()
            && axes.contains(&true)
            && !matches!(
                self.scroll_modes.get(id),
                Some(ScrollMode::Always | ScrollMode::Reserve)
            )
        {
            let next = auto_gutters(layout, axes);
            let active = gutters(layout);
            let current = std::array::from_fn(|axis| axes[axis] && active[axis]);
            if next != current && layout.size != Size::ZERO {
                changes.insert(id, next);
            } else if !changes.is_empty() {
                changes.remove(&id);
            }
        }
        if let Some(index) = self.query_paddings.iter().position(|&(node, _)| node == id) {
            let (_, padding) = self.query_paddings.swap_remove(index);
            layout.padding = padding;
        }
        if let Some(natural) = self.natural_boxes.get(id) {
            layout.padding = natural.padding;
            layout.border = natural.border;
        }
        let node = &mut self.nodes[id];
        let old = std::mem::replace(&mut node.measured, layout);
        if old != layout {
            node.queue_post(id, self.changed);
        }
        if self.flags[id].scrolls() {
            let previous = ScrollGeometry::from(old);
            if previous != ScrollGeometry::from(layout) {
                if let Some(overlay) = &mut self.overlay_scroll_geometry {
                    overlay.entry(id).or_insert(previous);
                } else {
                    node.post = PostState::ScrollChanged;
                    self.a11y_changes.record(id, A11yChange::Transform);
                }
            }
        }
    }

    fn compute_child_layout(&mut self, id: TaffyId, mut input: LayoutInput) -> LayoutOutput {
        if self.work.deferred.is_some() {
            return LayoutOutput::HIDDEN;
        }
        let node = node_id(id);
        if self.nodes[node].flags.contains(LayoutFlags::EXITING) {
            return LayoutOutput::HIDDEN;
        }
        if input.run_mode == RunMode::PerformHiddenLayout {
            return self.hide_branch(id);
        }
        let depth = self.work.depth;
        sanitize_input(&mut input);
        if depth == 0 {
            return self.solve_segments(self.layout_request(id, input));
        }
        if depth == LAYOUT_SEGMENT_DEPTH {
            let request = self.layout_request(id, input);
            if let Some((_, output)) = self
                .work
                .completed
                .get(&id)
                .and_then(|entries| entries.iter().find(|(key, _)| *key == request))
            {
                return output.clone();
            }
            self.work.deferred = Some(request);
            return LayoutOutput::HIDDEN;
        }
        self.work.depth = depth + 1;
        let output = self.compute_node(id, node, input);
        self.work.depth = depth;
        output
    }
}

impl Solve<'_> {
    fn compute_node(&mut self, id: TaffyId, node: NodeId, mut input: LayoutInput) -> LayoutOutput {
        let mut on_split_spine = self.split.contains(node);
        let style = self.style(node);
        let visible = style.display != TaffyDisplay::None;
        let calc = |handle, basis| self.resolve_calc_value(handle, basis);
        let mut constraints = BorderBoxConstraints::resolve(style, input, calc);
        let (axes, parent_axes, derived) =
            self.resolve_axis_dimensions(node, style, &constraints, &mut input);
        if visible && self.queries.is_host(node) {
            let known = [input.known_dimensions.width, input.known_dimensions.height];
            let available = [input.available_space.width, input.available_space.height]
                .map(AvailableSpace::into_option);
            let size = std::array::from_fn(|axis| {
                axes[axis]
                    .then(|| constraints.query_dimension(axis, known[axis], available[axis]))
                    .flatten()
            });
            // Self queries arrange children inside these same dimensions on every probe.
            [input.known_dimensions.width, input.known_dimensions.height] =
                std::array::from_fn(|axis| size[axis].or(known[axis]));
            input.known_dimensions_are_definite.width |= size[0].is_some();
            input.known_dimensions_are_definite.height |= size[1].is_some();
            if self.evaluate_container_queries(node, size) {
                let calc = |handle, basis| self.resolve_calc_value(handle, basis);
                constraints = BorderBoxConstraints::resolve(self.style(node), input, calc);
                on_split_spine = self.split.contains(node);
            }
            if input.run_mode == RunMode::PerformLayout {
                let calc = |handle, basis| self.resolve_calc_value(handle, basis);
                let padding = self
                    .style(node)
                    .padding
                    .resolve_or_zero(input.parent_size.width, calc);
                if let Some((_, slot)) = self.query_paddings.iter_mut().find(|(id, _)| *id == node)
                {
                    *slot = padding;
                } else {
                    self.query_paddings.push((node, padding));
                }
            }
        }
        let style = self.style(node);
        let calc = |handle, basis| self.resolve_calc_value(handle, basis);
        let cell = matches!(
            self.flags[node].topology,
            Some(ContainerTopology::Stack | ContainerTopology::Frame)
        )
        .then(|| {
            let sizing = self.authored.axis_sizing(node, self.queries.value(node));
            let fallback = [style.size.width, style.size.height].map(|dim| {
                dim.into_option().map_or(AxisSizing::Auto, |n| {
                    AxisSizing::Fixed(super::Length::Px(n))
                })
            });
            let parent_stretch = self
                .box_parent(node)
                .map(|parent| {
                    self.authored.parent_placement(
                        parent,
                        self.nodes[parent].direction.unwrap_or_default(),
                        self.queries.value(parent),
                    )
                })
                .map_or([false; 2], |placement| placement.stretch);
            let stretched = [style.justify_self, style.align_self]
                .map(|align| align.map(|align| align == taffy::AlignSelf::STRETCH));
            std::array::from_fn(|axis| {
                single_cell_track(
                    if self.split.is_lead(node) && axis == 0 {
                        AxisSizing::SplitLead
                    } else {
                        sizing[axis].unwrap_or(fallback[axis])
                    },
                    parent_axes[axis],
                    stretched[axis].unwrap_or(parent_stretch[axis]),
                    derived[axis],
                )
            })
        });
        let frame = if on_split_spine && visible && !self.nodes[node].contents {
            if let Some(config) = self.split.scope(node) {
                let allow_available = self.box_parent(node).is_none_or(|parent| {
                    let parent = self.style(parent);
                    parent.display != TaffyDisplay::Flex
                        || !super::horizontal(parent.flex_direction)
                        || !(style.flex_grow > 0.0 && !style.flex_basis.is_auto())
                });
                SplitFrame::enter(config, style, &constraints, &mut input, allow_available)
            } else {
                self.active_split_frame
                    .map(|active| active.descend(style, calc))
            }
        } else if visible && self.nodes[node].contents {
            self.active_split_frame
        } else {
            None
        };
        constraints.clamp_child_available_space(&mut input);
        // A different speculative split can have changed a lead's projected width, even
        // when this probe's original solver inputs still have a cached result.
        if on_split_spine {
            self.split.sync_cache(node, frame, || {
                self.caches.clear(node, &mut self.nodes[node]);
            });
        }
        if input.run_mode == RunMode::PerformLayout && self.nodes[node].parent.is_some() {
            if self.is_boundary(node, input) {
                self.caches.contained.insert(node, input);
            } else if !self.caches.contained.is_empty() {
                self.caches.contained.remove(node);
            }
        }
        compute_cached_layout(self, id, input, |tree, id, input| {
            let previous = std::mem::replace(&mut tree.active_split_frame, frame);
            let previous_axes = std::mem::replace(&mut tree.active_axes, axes);
            let previous_cell = std::mem::replace(&mut tree.active_cell, cell);
            let previous_grid_auto_fit = std::mem::take(&mut tree.active_grid_auto_fit);
            let output = if tree.styles.reveals.contains_key(node) && visible {
                tree.layout_reveal(id, node, input)
            } else {
                if !tree.natural_boxes.is_empty()
                    && input.run_mode != RunMode::ComputeSize
                    && tree.natural_boxes.remove(node).is_some()
                {
                    tree.nodes[node].queue_post(node, tree.changed);
                }
                tree.layout_node(id, node, input)
            };
            tree.active_split_frame = previous;
            tree.active_axes = previous_axes;
            tree.active_cell = previous_cell;
            tree.active_grid_auto_fit = previous_grid_auto_fit;
            output
        })
    }
}

impl CacheTree for Solve<'_> {
    fn cache_get(&self, id: TaffyId, input: &LayoutInput) -> Option<LayoutOutput> {
        let node = node_id(id);
        let entry = &self.nodes[node];
        let input = entry.cache_input(*input, !self.reveals_absent(node));
        if entry.cache_id != NO_SLOT {
            return self
                .caches
                .entries
                .find(entry.cache_id, input, self.baselines);
        }
        self.caches.get_fixed(node, input)
    }

    fn cache_store(&mut self, id: TaffyId, input: &LayoutInput, output: LayoutOutput) {
        if self.work.deferred.is_some() {
            return;
        }
        let node = node_id(id);
        let fixed = self.fixed_box(node);
        let leaf = self.child_count(id) == 0 && !self.nodes[node].contents;
        let input = self.nodes[node].cache_input(*input, !self.reveals_absent(node));
        let entry = &mut self.nodes[node];
        if fixed {
            self.caches.entries.clear(&mut entry.cache_id);
            self.caches.store_fixed(node, input, &output);
        } else {
            self.caches.remove_fixed(node);
            entry.flags.set(LayoutFlags::LEAF_PROBES, leaf);
            if self
                .caches
                .entries
                .store(&mut entry.cache_id, input, &output, self.baselines)
            {
                entry.flags.insert(LayoutFlags::PROBES_DISCARDED);
            }
        }
    }

    fn cache_clear(&mut self, id: TaffyId) {
        let node = node_id(id);
        self.caches.remove(node, &mut self.nodes[node]);
    }
}

impl LayoutContainingBlock for Solve<'_> {
    type OofItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_oof_item_style(&self, id: TaffyId) -> &Style {
        self.outer_style(node_id(id))
    }

    // Layout uses logical pixels. Taffy's separate rounding walk is not scheduled.
    fn clear_hoisted_children(&mut self, _: TaffyId) {}
    fn add_hoisted_children(&mut self, _: TaffyId, _: &[TaffyId]) {}

    fn get_detailed_layout_info(&self, id: TaffyId) -> &DetailedLayoutInfo {
        self.caches
            .details
            .get(node_id(id))
            .unwrap_or(&DetailedLayoutInfo::None)
    }
}

impl LayoutFlexboxContainer for Solve<'_> {
    type FlexboxContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_flexbox_container_style(&self, id: TaffyId) -> &Style {
        self.container_style(node_id(id))
    }

    fn get_flexbox_child_style(&self, id: TaffyId) -> &Style {
        self.outer_style(node_id(id))
    }
}

impl LayoutGridContainer for Solve<'_> {
    type GridContainerStyle<'a>
        = GridStyleRef<'a>
    where
        Self: 'a;
    type GridItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_grid_container_style(&self, id: TaffyId) -> GridStyleRef<'_> {
        GridStyleRef {
            style: self.container_style(node_id(id)),
            cell: self.active_cell,
        }
    }

    fn get_grid_child_style(&self, id: TaffyId) -> &Style {
        self.outer_style(node_id(id))
    }

    fn set_detailed_grid_info(&mut self, id: TaffyId, info: DetailedGridInfo) {
        if self.work.deferred.is_none() {
            self.caches
                .details
                .insert(node_id(id), DetailedLayoutInfo::Grid(Box::new(info)));
        }
    }
}

pub(super) fn has_enclosing_solve(
    nodes: &LayoutNodes,
    id: NodeId,
    candidates: &rustc_hash::FxHashSet<NodeId>,
) -> bool {
    successors(nodes[id].parent, |&parent| nodes[parent].parent)
        .any(|parent| candidates.contains(&parent))
}
