//! Adapts the retained mirror to Taffy's layout algorithms for the duration of one solve.

use std::{
    cell::RefCell,
    hash::{BuildHasher, Hash, Hasher},
    iter::successors,
    sync::{Arc, Weak},
};

use rustc_hash::{FxBuildHasher, FxHashMap, FxHasher};
use slotmap::{Key, KeyData, SecondaryMap, SlotMap, SparseSecondaryMap, new_key_type};
use smallvec::SmallVec;
use taffy::prelude::{Style, length};
use taffy::style::{CompactLength, Contain, LengthPercentage, LengthPercentageAuto};
use taffy::tree::ScrollableOverflow;
use taffy::{
    Cache, CacheTree, DetailedGridInfo, DetailedLayoutInfo, Layout, LayoutContainingBlock,
    LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree,
    NodeId as TaffyId, RunMode, TraversePartialTree, compute_cached_layout, compute_flexbox_layout,
    compute_grid_layout, compute_hidden_layout, compute_oof_layout,
};

use super::{Direction, Display, Size, space_key};
use crate::{
    NodeId, NodeKind,
    semantics::{A11yChange, A11yChanges},
    tree::style::NodeFlags,
};

new_key_type! {
    pub(super) struct StyleId;
    struct LeafResultId;
}

thread_local! {
    static STYLE_ARENAS: RefCell<Vec<ResolvedStyles>> = const { RefCell::new(Vec::new()) };
}

/// The tree holds a portable lease, not Taffy's pointer-tagged styles. Taking the arena out
/// before solving also lets user measurement callbacks lay out a different tree on this thread.
#[derive(Debug, Default)]
pub(super) struct StyleLease(Option<Arc<()>>);

impl StyleLease {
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
        if style.is_null() || self.0.is_none() {
            return;
        }
        let removed = STYLE_ARENAS
            .try_with(|arenas| {
                let mut arenas = arenas.borrow_mut();
                if let Some(arena) = arenas.iter_mut().find(|arena| self.owns(arena)) {
                    arena.styles.release(style);
                    arena.popups.remove(node);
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
struct Interned<Id: Key, Value> {
    entries: SlotMap<Id, Shared<Value>>,
    buckets: FxHashMap<u64, SmallVec<[Id; 1]>>,
}

impl<Id: Key, Value> Default for Interned<Id, Value> {
    fn default() -> Self {
        Self {
            entries: SlotMap::with_key(),
            buckets: FxHashMap::default(),
        }
    }
}

impl<Id: Key, Value: PartialEq> Interned<Id, Value> {
    fn replace(
        &mut self,
        old: Id,
        value: Value,
        fingerprint: impl FnOnce(&Value) -> Option<u64>,
    ) -> Id {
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
            self.entries[id].users += 1;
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

    fn release(&mut self, id: Id) {
        let Some(item) = self.entries.get_mut(id) else {
            return;
        };
        item.users -= 1;
        if item.users == 0 {
            if let Some(key) = item.fingerprint {
                let bucket = self.buckets.get_mut(&key).expect("interned value bucket");
                bucket.retain(|other| *other != id);
                if bucket.is_empty() {
                    self.buckets.remove(&key);
                }
            }
            self.entries.remove(id);
        }
    }

    fn get(&self, id: Id) -> Option<&Value> {
        self.entries.get(id).map(|entry| &entry.value)
    }
}

/// Identical non-grid styles share one copy. Only a generational index lives on each node.
#[derive(Debug, Default)]
pub(super) struct ResolvedStyles {
    owner: Weak<()>,
    styles: Interned<StyleId, Style>,
    popups: SparseSecondaryMap<NodeId, ConstrainedStyle>,
}

#[derive(Debug)]
struct ConstrainedStyle {
    caps: Size<Option<f32>>,
    width: Option<f32>,
    style: Style,
}

impl ResolvedStyles {
    pub(super) fn checkin(self) {
        let _ = STYLE_ARENAS.try_with(|arenas| arenas.borrow_mut().push(self));
    }

    pub(super) fn sync(&mut self, node: NodeId, old: StyleId, style: Style) -> StyleId {
        let id = self.styles.replace(old, style, |style| {
            (style.grid_template_rows.is_empty() && style.grid_template_columns.is_empty())
                .then(|| style_fingerprint(style))
        });
        if id != old {
            self.popups.remove(node);
        }
        id
    }

    fn style(&self, id: StyleId) -> &Style {
        self.styles.get(id).expect("synced style")
    }

    pub(super) fn prepare_popup(
        &mut self,
        node: NodeId,
        id: StyleId,
        caps: Option<Size<Option<f32>>>,
        width: Option<f32>,
    ) -> bool {
        let caps = caps.unwrap_or(Size::NONE);
        if caps == Size::NONE && width.is_none() {
            return self.popups.remove(node).is_some();
        }
        let base = self.styles.get(id).expect("synced style");
        let entry = self
            .popups
            .entry(node)
            .expect("live popup")
            .or_insert_with(|| ConstrainedStyle {
                caps: Size::NONE,
                width: None,
                style: base.clone(),
            });
        if (entry.caps, entry.width) == (caps, width) {
            return false;
        }
        (entry.caps, entry.width) = (caps, width);
        let style = &mut entry.style;
        (style.min_size, style.max_size) = cap_sizes(base, caps);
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
}

pub(super) fn cap_sizes(
    base: &Style,
    caps: Size<Option<f32>>,
) -> (Size<LengthPercentageAuto>, Size<LengthPercentageAuto>) {
    (
        base.min_size.zip_map(caps, |min, cap| {
            if min.is_auto() {
                min
            } else {
                constrain(min, cap)
            }
        }),
        base.max_size.zip_map(caps, constrain),
    )
}

fn constrain(authored: LengthPercentageAuto, cap: Option<f32>) -> LengthPercentageAuto {
    cap.map_or(authored, |cap| {
        let raw = authored.into_raw();
        let resolved = match raw.tag() {
            CompactLength::LENGTH_TAG => raw.value(),
            CompactLength::PERCENT_TAG => raw.value() * cap,
            _ => cap,
        };
        LengthPercentageAuto::length(resolved.min(cap))
    })
}

fn style_fingerprint(style: &Style) -> u64 {
    let mut hash = FxHasher::default();
    let mut write = |value: CompactLength| {
        hash.write_u64((u64::from(value.value().to_bits()) << 8) | value.tag() as u64);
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
        style.direction as u8,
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
}

#[derive(Debug, Default)]
pub(super) struct LayoutNode {
    pub(super) style: StyleId,
    pub(super) direction: Option<Direction>,
    pub(super) parent: Option<NodeId>,
    pub(super) measured: Layout,
    pub(super) post: PostState,
}

impl LayoutNode {
    pub(super) fn queue_post(&mut self, id: NodeId, changed: &mut Vec<NodeId>) {
        if self.post == PostState::Clean {
            self.post = PostState::Dirty;
            changed.push(id);
        }
    }
}

#[derive(Debug, PartialEq)]
struct LeafResult {
    input: LayoutInput,
    size: Size<f32>,
    overflow: ScrollableOverflow,
}

impl LeafResult {
    fn input(mut input: LayoutInput) -> LayoutInput {
        input.available_space = input
            .known_dimensions
            .zip_map(input.available_space, |known, available| {
                known.map_or(available, taffy::AvailableSpace::Definite)
            });
        input
    }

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

/// Fixed boxes retain a size probe and the final result, including measured overflow, without
/// Taffy's nine intrinsic probe slots. Equal results share storage after each leaf is measured.
#[derive(Debug, Default)]
pub(super) struct LayoutCaches {
    fixed: SecondaryMap<NodeId, [LeafResultId; 2]>,
    results: Interned<LeafResultId, LeafResult>,
    full: SparseSecondaryMap<NodeId, Box<Cache>>,
    details: SparseSecondaryMap<NodeId, DetailedLayoutInfo>,
    pub(super) contained: SparseSecondaryMap<NodeId, LayoutInput>,
}

impl LayoutCaches {
    pub(super) fn clear(&mut self, id: NodeId) {
        self.remove_fixed(id);
        if let Some(cache) = self.full.get_mut(id) {
            cache.clear();
        }
    }

    pub(super) fn remove(&mut self, id: NodeId) {
        self.remove_fixed(id);
        self.full.remove(id);
        self.details.remove(id);
        self.contained.remove(id);
    }

    fn remove_fixed(&mut self, id: NodeId) {
        if let Some(keys) = self.fixed.remove(id) {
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
        let result = self.results.get(self.fixed.get(id)?[slot])?;
        (result.input == LeafResult::input(input))
            .then(|| LayoutOutput::from_sizes(result.size, result.overflow))
    }

    fn store_fixed(&mut self, id: NodeId, input: LayoutInput, output: LayoutOutput) {
        let Some(index) = Self::fixed_slot(input.run_mode) else {
            return;
        };
        self.full.remove(id);
        let slot = &mut self.fixed.entry(id).expect("live layout node").or_default()[index];
        let result = LeafResult {
            input: LeafResult::input(input),
            size: output.size,
            overflow: output.scrollable_overflow_rect,
        };
        *slot = self
            .results
            .replace(*slot, result, |result| Some(result.fingerprint()));
    }
}

type Nodes = SecondaryMap<NodeId, LayoutNode>;
pub(super) type Children = SparseSecondaryMap<NodeId, SmallVec<[NodeId; 4]>>;
type Measure<'a> = dyn FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput + 'a;

pub(super) fn children_of(children: &Children, node: NodeId) -> &[NodeId] {
    children.get(node).map_or(&[], SmallVec::as_slice)
}

pub(super) struct Solve<'a> {
    pub(super) nodes: &'a mut Nodes,
    pub(super) children: &'a Children,
    pub(super) styles: &'a ResolvedStyles,
    pub(super) popup: Option<(NodeId, &'a Style)>,
    pub(super) kinds: &'a SecondaryMap<NodeId, NodeKind>,
    pub(super) flags: &'a SecondaryMap<NodeId, NodeFlags>,
    pub(super) caches: &'a mut LayoutCaches,
    pub(super) changed: &'a mut Vec<NodeId>,
    pub(super) measure: &'a mut Measure<'a>,
    pub(super) a11y_changes: &'a mut A11yChanges,
}

pub(super) fn taffy_id(id: NodeId) -> TaffyId {
    TaffyId::from(id.data().as_ffi())
}

fn node_id(id: TaffyId) -> NodeId {
    NodeId::from(KeyData::from_ffi(id.into()))
}

impl<'a> Solve<'a> {
    fn style(&self, id: NodeId) -> &'a Style {
        self.popup.filter(|&(root, _)| root == id).map_or_else(
            || self.styles.style(self.nodes[id].style),
            |(_, style)| style,
        )
    }

    /// Reuses the parent's constraints and placement instead of treating a contained node as
    /// a viewport root. Only its internal geometry and scroll extent can change.
    pub(super) fn compute_contained(&mut self, node: NodeId, input: LayoutInput) {
        let id = taffy_id(node);
        let output = self.compute_child_layout(id, input);
        let layout = Layout {
            scrollable_overflow_rect: output.scrollable_overflow_rect,
            ..self.nodes[node].measured
        };
        self.set_unrounded_layout(id, &layout);
    }

    fn fixed_box(&self, node: NodeId) -> bool {
        if !matches!(self.kinds[node], NodeKind::Box) || self.children.contains_key(node) {
            return false;
        }
        let style = self.style(node);
        matches!(style.display, Display::Flex | Display::Grid)
            && [style.size.width, style.size.height]
                .into_iter()
                .all(|dim| dim.into_option().is_some_and(f32::is_finite))
    }
}

impl TraversePartialTree for Solve<'_> {
    type ChildIter<'a>
        = std::iter::Map<std::iter::Copied<std::slice::Iter<'a, NodeId>>, fn(NodeId) -> TaffyId>
    where
        Self: 'a;

    fn child_ids(&self, id: TaffyId) -> Self::ChildIter<'_> {
        children_of(self.children, node_id(id))
            .iter()
            .copied()
            .map(taffy_id)
    }

    fn child_count(&self, id: TaffyId) -> usize {
        children_of(self.children, node_id(id)).len()
    }

    fn get_child_id(&self, id: TaffyId, index: usize) -> TaffyId {
        taffy_id(children_of(self.children, node_id(id))[index])
    }
}

impl LayoutPartialTree for Solve<'_> {
    type CustomIdent = String;
    type CoreContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_core_container_style(&self, id: TaffyId) -> &Style {
        self.style(node_id(id))
    }

    fn set_unrounded_layout(&mut self, id: TaffyId, layout: &Layout) {
        let id = node_id(id);
        let node = &mut self.nodes[id];
        let old = std::mem::replace(&mut node.measured, *layout);
        if old != *layout {
            node.queue_post(id, self.changed);
        }
        if (old.scrollable_overflow_rect != layout.scrollable_overflow_rect
            || old.scrollbar_size != layout.scrollbar_size)
            && self.flags[id].scrolls()
        {
            self.a11y_changes.record(id, A11yChange::Transform);
        }
    }

    fn compute_child_layout(&mut self, id: TaffyId, input: LayoutInput) -> LayoutOutput {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return compute_hidden_layout(self, id);
        }
        let node = node_id(id);
        if input.run_mode == RunMode::PerformLayout
            && self.nodes[node].parent.is_some()
            && self.style(node).contain == Contain::LAYOUT
        {
            self.caches.contained.insert(node, input);
        }
        compute_cached_layout(self, id, input, |tree, id, input| {
            let display = tree.flags[node].display;
            let mut result = match (display, tree.child_count(id) > 0) {
                (Display::None, _) => compute_hidden_layout(tree, id),
                (Display::Flex, true) => compute_flexbox_layout(tree, id, input),
                (Display::Grid, true) => compute_grid_layout(tree, id, input),
                _ => {
                    let style = tree.style(node);
                    (tree.measure)(input, node, style)
                }
            };
            if input.run_mode == RunMode::PerformLayout {
                compute_oof_layout(tree, id, &mut result);
            }
            result
        })
    }
}

impl CacheTree for Solve<'_> {
    fn cache_get(&self, id: TaffyId, input: &LayoutInput) -> Option<LayoutOutput> {
        let node = node_id(id);
        if let Some(cache) = self.caches.full.get(node) {
            return cache.get(input);
        }
        self.caches.get_fixed(node, *input)
    }

    fn cache_store(&mut self, id: TaffyId, input: &LayoutInput, output: LayoutOutput) {
        let node = node_id(id);
        if self.fixed_box(node) {
            self.caches.store_fixed(node, *input, output);
        } else {
            self.caches.remove_fixed(node);
            self.caches
                .full
                .entry(node)
                .expect("live layout node")
                .or_default()
                .store(input, output);
        }
    }

    fn cache_clear(&mut self, id: TaffyId) {
        let node = node_id(id);
        self.caches.clear(node);
        self.caches.details.remove(node);
        self.caches.contained.remove(node);
    }
}

impl LayoutContainingBlock for Solve<'_> {
    type OofItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_oof_item_style(&self, id: TaffyId) -> &Style {
        self.style(node_id(id))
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
        self.style(node_id(id))
    }

    fn get_flexbox_child_style(&self, id: TaffyId) -> &Style {
        self.style(node_id(id))
    }
}

impl LayoutGridContainer for Solve<'_> {
    type GridContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type GridItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_grid_container_style(&self, id: TaffyId) -> &Style {
        self.style(node_id(id))
    }

    fn get_grid_child_style(&self, id: TaffyId) -> &Style {
        self.style(node_id(id))
    }

    fn set_detailed_grid_info(&mut self, id: TaffyId, info: DetailedGridInfo) {
        self.caches
            .details
            .insert(node_id(id), DetailedLayoutInfo::Grid(Box::new(info)));
    }
}

pub(super) fn has_enclosing_solve(
    nodes: &Nodes,
    id: NodeId,
    candidates: &rustc_hash::FxHashSet<NodeId>,
) -> bool {
    successors(nodes[id].parent, |&parent| nodes[parent].parent)
        .any(|parent| candidates.contains(&parent))
}
