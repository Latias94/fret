//! Geometry for virtualized lists, grids, and trees.

#![forbid(unsafe_code)]

use std::{collections::HashMap, hash::Hash, ops::Range};

use fret_core::{
    ChangeSource, NodeId, NodeKind, NodeStyle, OccupantEpoch, OccupantId, SeatId, SeatStamp,
    TreeId, UiTree, behaviors::Interaction, semantics::SemanticsRole,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

const BRANCH_CAPACITY: usize = 8;
const SCENE_ORIGIN_SPAN: f64 = 4096.0;
const REBASE_THRESHOLD: f64 = 131_072.0;

#[derive(Debug, Clone, Copy)]
struct Run {
    count: usize,
    size: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct Extent {
    count: usize,
    size: ExtentSum,
}

/// Keep the rounding residual when folding runs and branch summaries. Round
/// only at the public boundary so prefix and lookup see the same coordinates.
#[derive(Debug, Clone, Copy, Default)]
struct ExtentSum {
    high: f64,
    low: f64,
}

impl ExtentSum {
    fn run(count: usize, size: f64) -> Self {
        let count = count as f64;
        let high = count * size;
        Self {
            high,
            low: if high.is_finite() {
                count.mul_add(size, -high)
            } else {
                0.0
            },
        }
    }

    fn add(self, other: Self) -> Self {
        let high = self.high + other.high;
        if !high.is_finite() {
            return Self { high, low: 0.0 };
        }
        let other_part = high - self.high;
        let error = (self.high - (high - other_part)) + (other.high - other_part);
        let low = self.low + other.low + error;
        let rounded = high + low;
        Self {
            high: rounded,
            low: low - (rounded - high),
        }
    }

    fn rounded(self) -> f64 {
        self.high
    }
}

#[derive(Debug, Clone)]
struct Branch {
    children: Vec<Node>,
    extent: Extent,
    height: u8,
}

// Each leaf stores a run inline in its parent. An empty or single-run tree owns no heap.
#[derive(Debug, Clone)]
enum Node {
    Run(Run),
    Branch(Box<Branch>),
}

impl Node {
    fn extent(&self) -> Extent {
        match self {
            Self::Run(run) => Extent {
                count: run.count,
                size: ExtentSum::run(run.count, run.size),
            },
            Self::Branch(branch) => branch.extent,
        }
    }

    fn height(&self) -> u8 {
        match self {
            Self::Run(_) => 0,
            Self::Branch(branch) => branch.height,
        }
    }

    fn group(mut children: Vec<Self>) -> Option<Self> {
        match children.len() {
            0 | 1 => children.pop(),
            _ => Some(Self::branch(children)),
        }
    }

    fn branch(children: Vec<Self>) -> Self {
        let height = children.first().map_or(1, |node| node.height() + 1);
        let mut branch = Branch {
            children,
            extent: Extent::default(),
            height,
        };
        branch.refresh();
        Self::Branch(Box::new(branch))
    }

    fn edge_run(&self, back: bool) -> Run {
        match self {
            Self::Run(run) => *run,
            Self::Branch(branch) => {
                let index = if back { branch.children.len() - 1 } else { 0 };
                branch.children[index].edge_run(back)
            }
        }
    }

    fn join(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        let (left, right) = match (left, right) {
            (Some(left), Some(right)) => (left, right),
            (left, right) => return left.or(right),
        };
        let (first, second) = Self::join_level(left, right);
        Some(match second {
            Some(second) => Self::branch(vec![first, second]),
            None => first,
        })
    }

    // Returns one or two nodes at the greater input height. Only the joining spine changes.
    fn join_level(left: Self, right: Self) -> (Self, Option<Self>) {
        match (left, right) {
            (Self::Branch(left), right) if left.height > right.height() => {
                left.insert_edge(right, true)
            }
            (left, Self::Branch(right)) if left.height() < right.height => {
                right.insert_edge(left, false)
            }
            (Self::Branch(mut left), Self::Branch(mut right))
                if left.children.len() + right.children.len() <= BRANCH_CAPACITY =>
            {
                left.children.append(&mut right.children);
                left.refresh();
                (Self::Branch(left), None)
            }
            (left, right) => (left, Some(right)),
        }
    }

    fn split(self, count: usize) -> [Option<Self>; 2] {
        if count == 0 {
            return [None, Some(self)];
        }
        if count >= self.extent().count {
            return [Some(self), None];
        }
        match self {
            Self::Run(run) => [
                Some(Self::Run(Run { count, ..run })),
                Some(Self::Run(Run {
                    count: run.count - count,
                    ..run
                })),
            ],
            Self::Branch(mut branch) => {
                let mut within = count;
                let index = branch.children.iter().position(|child| {
                    let child_count = child.extent().count;
                    if within < child_count {
                        true
                    } else {
                        within -= child_count;
                        false
                    }
                });
                let Some(index) = index else {
                    return [Some(Self::Branch(branch)), None];
                };
                let mut right = branch.children.split_off(index);
                let [head, tail] = right.remove(0).split(within);
                [
                    Self::join(Self::group(branch.children), head),
                    Self::join(tail, Self::group(right)),
                ]
            }
        }
    }

    fn concat(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        let (Some(last), Some(first)) = (
            left.as_ref().map(|node| node.edge_run(true)),
            right.as_ref().map(|node| node.edge_run(false)),
        ) else {
            return left.or(right);
        };
        if last.size != first.size {
            return Self::join(left, right);
        }
        let left = left.and_then(|node| {
            let keep = node.extent().count - last.count;
            let [head, _] = node.split(keep);
            head
        });
        let right = right.and_then(|node| {
            let [_, tail] = node.split(first.count);
            tail
        });
        let combined = Self::Run(Run {
            count: last.count + first.count,
            size: last.size,
        });
        Self::join(Self::join(left, Some(combined)), right)
    }

    fn descend(&self, right: impl Fn(usize, f64) -> bool) -> (Run, usize, ExtentSum, f64) {
        let mut node = self;
        let (mut band, mut lower, mut upper) =
            (0, ExtentSum::default(), self.extent().size.rounded());
        loop {
            match node {
                Self::Run(run) => return (*run, band, lower, upper),
                Self::Branch(branch) => {
                    let [siblings @ .., last] = branch.children.as_slice() else {
                        // Branches are built with at least two children.
                        return (
                            Run {
                                count: 0,
                                size: 1.0,
                            },
                            band,
                            lower,
                            upper,
                        );
                    };
                    node = last;
                    for child in siblings {
                        let extent = child.extent();
                        let end = lower.add(extent.size);
                        let boundary = end.rounded().min(upper);
                        let next = band + extent.count;
                        if !right(next, boundary) {
                            node = child;
                            upper = boundary;
                            break;
                        }
                        (band, lower) = (next, end);
                    }
                }
            }
        }
    }

    fn resize_single(&mut self, mut band: usize, size: f64) -> bool {
        match self {
            Self::Run(run) if run.count == 1 => {
                run.size = size;
                true
            }
            Self::Run(_) => false,
            Self::Branch(branch) => {
                for child in &mut branch.children {
                    let count = child.extent().count;
                    if band < count {
                        if child.resize_single(band, size) {
                            branch.refresh();
                            return true;
                        }
                        break;
                    }
                    band -= count;
                }
                false
            }
        }
    }
}

impl Branch {
    fn refresh(&mut self) {
        // Recompute from positive totals. Updating by subtraction loses small bands.
        self.extent = self.children.iter().fold(Extent::default(), |sum, child| {
            let extent = child.extent();
            Extent {
                count: sum.count + extent.count,
                size: sum.size.add(extent.size),
            }
        });
    }

    fn insert_edge(mut self: Box<Self>, node: Node, back: bool) -> (Node, Option<Node>) {
        let index = if back { self.children.len() - 1 } else { 0 };
        let edge = self.children.remove(index);
        let (first, second) = if back {
            Node::join_level(edge, node)
        } else {
            Node::join_level(node, edge)
        };
        self.children.insert(index, first);
        if let Some(second) = second {
            self.children.insert(index + 1, second);
        }
        let overflow = (self.children.len() > BRANCH_CAPACITY)
            .then(|| Node::branch(self.children.split_off(self.children.len() / 2)));
        self.refresh();
        (Node::Branch(self), overflow)
    }
}

/// Run-length compressed order-statistic B-tree of positive finite band sizes.
///
/// Queries descend by row count or cumulative extent. Mutations rebuild the summaries
/// on the affected paths. The public name also serves callers that supply explicit sizes
/// when constructing a virtual axis.
#[derive(Debug, Clone, Default)]
pub struct SegmentTree {
    root: Option<Node>,
}

impl SegmentTree {
    /// Builds the index from the supplied band sizes in order.
    /// Returns `None` for invalid sizes or unrepresentable counts or sums.
    pub fn new(sizes: Vec<f64>) -> Option<Self> {
        Self::from_sizes(sizes).ok()
    }

    fn uniform(count: usize, size: f64) -> Option<Self> {
        (valid_size(size) && (count as f64 * size).is_finite()).then(|| Self {
            root: (count != 0).then_some(Node::Run(Run { count, size })),
        })
    }

    fn from_sizes(sizes: impl IntoIterator<Item = f64>) -> Result<Self, VirtualAxisError> {
        let mut level = Vec::new();
        let mut run: Option<Run> = None;
        for size in sizes {
            if !valid_size(size) {
                return Err(VirtualAxisError::InvalidSize);
            }
            if let Some(last) = &mut run
                && last.size == size
            {
                last.count += 1;
            } else if let Some(last) = run.replace(Run { count: 1, size }) {
                level.push(Node::Run(last));
            }
        }
        if level.is_empty() {
            return run.map_or(Ok(Self::default()), |run| {
                Self::uniform(run.count, run.size).ok_or(VirtualAxisError::Overflow)
            });
        }
        level.extend(run.map(Node::Run));
        while level.len() > 1 {
            let count = level.len();
            let parents = count.div_ceil(BRANCH_CAPACITY);
            let mut children = level.into_iter();
            level = (0..parents)
                .map(|index| {
                    let width = count / parents + usize::from(index < count % parents);
                    Node::branch(children.by_ref().take(width).collect())
                })
                .collect();
        }
        let tree = Self { root: level.pop() };
        if tree.total().is_finite() {
            Ok(tree)
        } else {
            Err(VirtualAxisError::Overflow)
        }
    }

    /// Returns the number of represented bands.
    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |node| node.extent().count)
    }

    /// Reports whether the index is empty.
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// Returns the full extent in the caller's units.
    pub fn total(&self) -> f64 {
        self.root
            .as_ref()
            .map_or(0.0, |node| node.extent().size.rounded())
    }

    /// Returns the size of a zero-based band, if present.
    pub fn size(&self, band: usize) -> Option<f64> {
        let root = self.root.as_ref().filter(|_| band < self.len())?;
        Some(root.descend(|next, _| next <= band).0.size)
    }

    /// Returns the leading offset of a band, or the total extent past the end.
    pub fn prefix(&self, band: usize) -> f64 {
        let Some(root) = self.root.as_ref().filter(|_| band < self.len()) else {
            return self.total();
        };
        let (run, first, lower, upper) = root.descend(|next, _| next <= band);
        lower
            .add(ExtentSum::run(band - first, run.size))
            .rounded()
            .min(upper)
    }

    /// Finds the containing band, or `len()` at or beyond the end.
    pub fn lookup(&self, offset: f64) -> usize {
        let offset = offset.max(0.0);
        let Some(root) = self.root.as_ref().filter(|_| offset < self.total()) else {
            return self.len();
        };
        let (run, first, lower, upper) = root.descend(|_, boundary| boundary <= offset);
        let boundary = |band: usize| {
            lower
                .add(ExtentSum::run(band, run.size))
                .rounded()
                .min(upper)
        };
        let estimate = (((offset - lower.rounded()) / run.size) as usize).min(run.count - 1);
        if boundary(estimate) <= offset
            && (estimate + 1 == run.count || boundary(estimate + 1) > offset)
        {
            return first + estimate;
        }
        // Resolve rounding ties against the same absolute boundaries as prefix().
        let (mut left, mut right) = (0, run.count);
        while right - left > 1 {
            let mid = left + (right - left) / 2;
            if boundary(mid) <= offset {
                left = mid;
            } else {
                right = mid;
            }
        }
        first + left
    }

    /// Replaces one band's size. Invalid requests leave the index intact.
    pub fn resize(&mut self, band: usize, size: f64) -> Option<f64> {
        if !valid_size(size) {
            return None;
        }
        let old = self.size(band)?;
        if old != size
            && !(self.total().max(size) < f64::MAX / 2.0
                && band.checked_sub(1).and_then(|left| self.size(left)) != Some(size)
                && self.size(band + 1) != Some(size)
                && self.root.as_mut()?.resize_single(band, size))
        {
            self.replace(band..band + 1, Self::uniform(1, size)?).ok()?;
        }
        Some(size - old)
    }

    fn replace(&mut self, range: Range<usize>, insert: Self) -> Result<(), VirtualAxisError> {
        if range.is_empty() && insert.is_empty() {
            return Ok(());
        }
        // Only extreme sums require a transactional copy to check overflow after grouping.
        let can_overflow = self.total().max(insert.total()) >= f64::MAX / 2.0;
        let original = if can_overflow {
            self.root.clone()
        } else {
            self.root.take()
        };
        let [before, tail] = original.map_or([None, None], |node| node.split(range.start));
        let after = tail.and_then(|node| {
            let [_, after] = node.split(range.len());
            after
        });
        let root = Node::concat(Node::concat(before, insert.root), after);
        if root
            .as_ref()
            .is_some_and(|node| !node.extent().size.rounded().is_finite())
        {
            return Err(VirtualAxisError::Overflow);
        }
        self.root = root;
        Ok(())
    }
}

fn valid_size(size: f64) -> bool {
    size.is_finite() && size > 0.0
}

/// Initial main-axis band sizes for a [`VirtualAxis`].
#[derive(Debug, Clone)]
pub enum SizeModel {
    /// Every band has the same positive, finite size.
    Uniform(f64),
    /// Each band has an independent size and participates in prefix-sum lookup.
    Variable(SegmentTree),
}

/// How a revealed band should align within the available viewport.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScrollAlign {
    /// Align its leading edge with the viewport start.
    Start,
    /// Align its center with the viewport center.
    Center,
    /// Align its trailing edge with the viewport end.
    End,
    /// Use the smallest scroll change that shows as much of the band as possible.
    #[default]
    Nearest,
}

/// Which reading position to preserve across geometry changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScrollAnchor {
    /// Preserves the leading band and intra-band offset where possible.
    #[default]
    Start,
    /// Follows the end when the viewport was already at its scroll limit.
    End,
}

/// Viewport and reading position captured before geometry changes.
///
/// Create it with [`VirtualAxis::begin_frame`] and pass it to the splice and planning methods.
#[derive(Debug)]
pub struct ScrollFrame {
    original: f64,
    viewport: f64,
    band: Option<usize>,
    within: f64,
    follow_end: bool,
}

/// Item and viewport position of the sticky header selected by a plan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StickyHeader {
    /// Zero-based item index of the header.
    pub index: usize,
    /// Offset from the viewport start. The next header can make this negative.
    pub offset: f64,
}

/// A viewport's realized item window, extra pins, and corrected scroll position.
#[derive(Debug, PartialEq)]
#[non_exhaustive]
pub struct VirtualPlan {
    /// Half-open range of items whose bands intersect the viewport.
    pub visible: Range<usize>,
    /// Half-open range including visible items and admitted overscan.
    pub window: Range<usize>,
    /// Sorted, unique item indices to keep resident outside `window`.
    pub pinned_indices: Vec<usize>,
    /// Active sticky header, if the viewport intersects its section.
    pub sticky: Option<StickyHeader>,
    /// Corrected scroll position in content coordinates, clamped to the viewport's scroll limit.
    pub scroll_offset: f64,
    /// Corrected position minus the offset captured at the start of the frame.
    pub scroll_delta: f64,
}

impl VirtualPlan {
    /// Iterates each planned item once, with the contiguous window before extra pins.
    pub fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.window
            .clone()
            .chain(self.pinned_indices.iter().copied())
    }

    /// Reserves visible items and pins (including sticky) before spending slots on overscan.
    /// On failure the plan is unchanged; the error carries the required slot count.
    fn fit(&mut self, capacity: usize) -> Result<(), usize> {
        let required = self.visible.len() + self.pinned_indices.len();
        if required > capacity {
            return Err(required);
        }
        let mut window = self.visible.clone();
        let mut remaining = capacity - required;
        while window != self.window {
            let before = window
                .start
                .checked_sub(1)
                .filter(|&index| index >= self.window.start);
            let after = (window.end < self.window.end).then_some(window.end);
            let mut progressed = false;
            for index in before.into_iter().chain(after) {
                let pinned = self.pinned_indices.binary_search(&index).is_ok();
                if remaining == 0 && !pinned {
                    continue;
                }
                remaining -= usize::from(!pinned);
                window.start = window.start.min(index);
                window.end = window.end.max(index + 1);
                progressed = true;
            }
            if !progressed {
                break;
            }
        }
        self.pinned_indices.retain(|index| !window.contains(index));
        self.window = window;
        Ok(())
    }
}

/// The reading position of a logical key before the bands are reordered or replaced.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadingAnchor<K> {
    /// Logical key to find after the model changes.
    pub key: K,
    /// Original band index, used as a fallback if the key cannot be resolved.
    pub index: usize,
    /// Main-axis distance from the start of the original band.
    pub within_row_offset: f64,
    /// Whether end anchoring should follow the new scroll limit.
    pub at_tail: bool,
}

impl<K> ReadingAnchor<K> {
    /// Records a logical key and its band at the viewport's current reading position.
    /// Supply the band index and key corresponding to the original model.
    pub fn capture(
        axis: &VirtualAxis,
        offset: f64,
        viewport: f64,
        anchor: ScrollAnchor,
        index: usize,
        key: K,
    ) -> Self {
        let frame = axis.begin_frame(offset, viewport, anchor);
        let offset = frame.original.clamp(0.0, axis.scroll_limit(viewport));
        Self {
            key,
            index,
            within_row_offset: (offset - axis.prefix(index)).max(0.0),
            at_tail: frame.follow_end,
        }
    }

    /// The resolved band is the same key or the caller's nearest surviving old neighbor.
    pub fn restore(&self, axis: &VirtualAxis, viewport: f64, resolved_index: Option<usize>) -> f64 {
        let limit = axis.scroll_limit(viewport);
        if self.at_tail {
            return limit;
        }
        let Some(last) = axis.band_count().checked_sub(1) else {
            return 0.0;
        };
        let index = resolved_index.unwrap_or(self.index).min(last);
        let start = axis.prefix(index);
        let last_offset = axis.prefix(index + 1).next_down().max(start);
        (start + self.within_row_offset)
            .clamp(start, last_offset)
            .min(limit)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VirtualRange<K> {
    pub fallback_anchor: Option<K>,
    pub source: ChangeSource,
}

pub(crate) enum VirtualFocusOutcome<T> {
    Pending,
    Ready(T),
    Rejected,
}

/// Pending focus of a logical item, tied to its seat, live owner, and presentation.
#[derive(Debug)]
pub struct VirtualFocusRequest<K> {
    /// Logical item to reveal and focus, even if it has no resident slot yet.
    pub key: K,
    /// Surface that received the request.
    pub surface: NodeId,
    /// Seat whose focus ownership must still match.
    pub seat: SeatId,
    pub(crate) seat_stamp: SeatStamp,
    /// Sequence assigned by [`VirtualFocus`] when the request was admitted.
    pub sequence: u64,
    owner: OccupantId,
    presenting: NodeId,
    surface_occupant: OccupantId,
    focus_revision: u64,
    invalidated: bool,
    pub(crate) range: Option<VirtualRange<K>>,
    pub(crate) rename: bool,
}

impl<K> VirtualFocusRequest<K> {
    pub(crate) fn owner(&self) -> NodeId {
        self.owner.node
    }

    /// Verifies the owner occupant, seat focus, and surface before using the request.
    pub fn is_current(&self, tree: &UiTree, owner: NodeId) -> bool {
        !self.invalidated
            && self.owner.node == owner
            && self.owner.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat_stamp)
            && self.focus_revision == tree.focus_revision_for_seat(self.seat)
            && tree.focused_for_seat(self.seat) == Some(owner)
            && tree.focus_surface(self.seat) == Some(self.surface)
            && self.presenting == presenting_root(tree, owner)
            && self.surface_occupant.is_live_in(tree)
            && tree.window_has_focus(self.surface)
            && tree.can_interact_for_seat(self.surface, self.seat, owner, Interaction::Activate)
    }

    /// Computes the reveal for this request after checking its focus and presentation lease.
    pub fn reveal_with_insets(
        &self,
        tree: &UiTree,
        axis: &VirtualAxis,
        index: usize,
        offset: f64,
        viewport: f64,
        insets: [f64; 2],
    ) -> Option<f64> {
        self.is_current(tree, self.owner.node).then_some(())?;
        axis.scroll_to_index_with_insets(index, ScrollAlign::Nearest, offset, viewport, insets)
    }

    /// Validates a resident item before publishing focus for this request.
    pub fn resolve_occupant(&self, tree: &UiTree, item: OccupantId) -> Option<NodeId> {
        (self.is_current(tree, self.owner.node)
            && item.is_live_in(tree)
            && presenting_root(tree, item.node) == self.presenting
            && tree.can_interact_for_seat(
                self.surface,
                self.seat,
                item.node,
                Interaction::Activate,
            ))
        .then_some(item.node)
    }

    pub(crate) fn resolve_candidate(
        &self,
        tree: &UiTree,
        candidate: Option<OccupantId>,
    ) -> VirtualFocusOutcome<NodeId> {
        match candidate {
            Some(item) => self
                .resolve_occupant(tree, item)
                .map_or(VirtualFocusOutcome::Rejected, VirtualFocusOutcome::Ready),
            None if self.is_current(tree, self.owner.node) => VirtualFocusOutcome::Pending,
            None => VirtualFocusOutcome::Rejected,
        }
    }

    /// Returns the resident item node if both the request and its captured slot are still live.
    pub fn resolve_slot(
        &self,
        tree: &UiTree,
        owner: NodeId,
        pool: &NodePool<K>,
        token: NodeSlotToken,
    ) -> Option<NodeId>
    where
        K: Eq + Hash,
    {
        (self.owner.node == owner).then_some(())?;
        pool.resolve_slot(tree, &self.key, token)?;
        self.resolve_occupant(tree, token.occupant())
    }
}

/// Reveal on request, then validate ownership and slot occupancy before publishing focus.
#[derive(Debug)]
pub struct VirtualFocus<K, S = SeatId> {
    pending: SmallVec<[VirtualFocusRequest<K>; 1]>,
    cursors: FxHashMap<S, K>,
    sequence: u64,
}

impl<K> Default for VirtualFocus<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, S: Eq + Hash> VirtualFocus<K, S> {
    fn new() -> Self {
        Self {
            pending: SmallVec::new(),
            cursors: FxHashMap::default(),
            sequence: 0,
        }
    }

    /// Moves focus to the live collection owner and records a request for the logical item.
    ///
    /// A successfully admitted request replaces the seat's previous request.
    pub fn request(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        owner: NodeId,
        seat: SeatId,
        key: K,
    ) -> bool {
        if !tree.window_has_focus(surface)
            || !tree.can_interact_for_seat(surface, seat, owner, Interaction::Activate)
        {
            return false;
        }
        if tree.focused_for_seat(seat) != Some(owner) || tree.focus_surface(seat) != Some(surface) {
            let _ = tree.set_focus_for_seat(surface, seat, owner);
        }
        let (Some(owner_occupant), Some(surface_occupant)) =
            (tree.occupant_id(owner), tree.occupant_id(surface))
        else {
            return false;
        };
        let request = VirtualFocusRequest {
            key,
            surface,
            seat,
            seat_stamp: tree.seat_stamp(seat),
            sequence: self.sequence.wrapping_add(1),
            owner: owner_occupant,
            presenting: presenting_root(tree, owner),
            surface_occupant,
            focus_revision: tree.focus_revision_for_seat(seat),
            invalidated: false,
            range: None,
            rename: false,
        };
        if !request.is_current(tree, owner) {
            return false;
        }
        self.sequence = request.sequence;
        if let Some(previous) = self
            .pending
            .iter_mut()
            .find(|previous| previous.seat == seat)
        {
            *previous = request;
        } else {
            self.pending.push(request);
        }
        true
    }

    /// Borrows the pending request for a seat. Validate it before publishing focus.
    pub fn get(&self, seat: SeatId) -> Option<&VirtualFocusRequest<K>> {
        self.pending.iter().find(|request| request.seat == seat)
    }

    /// Borrows the first stored request, when any seat has a pending reveal.
    pub fn first(&self) -> Option<&VirtualFocusRequest<K>> {
        self.pending.first()
    }

    /// Iterates the stored requests across seats, including any awaiting validation.
    pub fn iter(&self) -> impl Iterator<Item = &VirtualFocusRequest<K>> {
        self.pending.iter()
    }

    pub(crate) fn request_rename(&mut self, tree: &UiTree, owner: NodeId, seat: SeatId) -> bool {
        let Some(request) = self
            .pending
            .iter_mut()
            .find(|request| request.seat == seat && request.is_current(tree, owner))
        else {
            return false;
        };
        request.rename = true;
        true
    }

    pub(crate) fn set_range(&mut self, seat: SeatId, range: VirtualRange<K>) -> bool {
        let Some(request) = self.pending.iter_mut().find(|request| request.seat == seat) else {
            return false;
        };
        request.range = Some(range);
        true
    }

    pub(crate) fn range_anchor(
        &self,
        tree: &UiTree,
        seat: SeatId,
        fallback: impl FnOnce() -> Option<K>,
    ) -> Option<K>
    where
        K: Clone,
    {
        self.get(seat)
            .filter(|request| request.is_current(tree, request.owner()))
            .and_then(|request| request.range.as_ref())
            .map_or_else(fallback, |range| range.fallback_anchor.clone())
    }

    pub(crate) fn take(&mut self, seat: SeatId) -> Option<VirtualFocusRequest<K>> {
        let index = self
            .pending
            .iter()
            .position(|request| request.seat == seat)?;
        Some(self.pending.remove(index))
    }

    pub(crate) fn cursor(&self, seat: S) -> Option<&K> {
        self.cursors.get(&seat)
    }

    pub(crate) fn cursors(&self) -> impl Iterator<Item = (S, &K)>
    where
        S: Copy,
    {
        self.cursors.iter().map(|(&seat, key)| (seat, key))
    }

    pub(crate) fn set_cursor(&mut self, seat: S, key: K) {
        self.cursors.insert(seat, key);
    }

    pub(crate) fn remove_cursor(&mut self, seat: S) {
        self.cursors.remove(&seat);
    }

    pub(crate) fn retain_cursors(&mut self, mut keep: impl FnMut(&mut K) -> bool) {
        self.cursors.retain(|_, key| keep(key));
    }

    pub(crate) fn clear_cursors(&mut self) {
        self.cursors.clear();
    }

    /// Invalidates a request when the host changes focus ownership outside the tree.
    pub fn note_focus_ownership_changed(&mut self, seat: SeatId) {
        for request in self
            .pending
            .iter_mut()
            .filter(|request| request.seat == seat)
        {
            request.invalidated = true;
        }
    }

    /// Report each presentation transition of an origin surface.
    pub fn note_surface_presentation_changed(&mut self, surface: NodeId) {
        for request in self
            .pending
            .iter_mut()
            .filter(|request| request.surface == surface)
        {
            request.invalidated = true;
        }
    }

    /// Discards the pending reveal for one seat.
    pub fn cancel(&mut self, seat: SeatId) {
        self.retain(|request| request.seat != seat);
    }

    /// Discards each request for which `keep` returns `false`.
    pub fn retain(&mut self, mut keep: impl FnMut(&VirtualFocusRequest<K>) -> bool) {
        self.pending.retain(|request| keep(request));
    }

    /// Discards all pending reveals without changing the tree's focus.
    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

impl<K> VirtualFocus<K, SeatStamp> {
    pub(crate) fn stamped() -> Self {
        Self::new()
    }

    pub(crate) fn prune_cursors(&mut self, tree: &UiTree) -> bool {
        let before = self.cursors.len();
        self.cursors
            .retain(|&stamp, _| tree.is_seat_stamp_live(stamp));
        self.cursors.len() != before
    }
}

fn presenting_root(tree: &UiTree, mut node: NodeId) -> NodeId {
    loop {
        if let Some(surface) = tree.layer_surface(node) {
            return surface;
        }
        let Some(parent) = tree.parent(node) else {
            return node;
        };
        node = parent;
    }
}

/// Items fill cross-axis lanes in order. Each band has one main-axis size.
/// Use the same units for sizes, viewport extents, and offsets, typically logical pixels.
#[derive(Debug, Clone)]
pub struct VirtualAxis {
    items: usize,
    lanes: usize,
    sizes: SegmentTree,
    default_size: Option<f64>,
}

/// Whole bands to insert into an axis using its existing size model.
#[derive(Debug, Clone, Copy)]
pub enum BandInsert<'a> {
    /// Number of bands to add at the axis's uniform size.
    Uniform(usize),
    /// Sizes of the new bands, in order.
    Variable(&'a [f64]),
}

impl BandInsert<'_> {
    fn len(self) -> usize {
        match self {
            Self::Uniform(count) => count,
            Self::Variable(sizes) => sizes.len(),
        }
    }
}

/// Invalid range, size, or count when inserting or replacing virtual bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualAxisError {
    /// Band range was reversed or extended past the end of the axis.
    BandRange,
    /// The inserted bands use a different size model than the axis.
    SizeModel,
    /// An inserted band size was non-finite or non-positive.
    InvalidSize,
    /// The resulting item count, size, or band storage cannot be represented.
    Overflow,
}

impl std::fmt::Display for VirtualAxisError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::BandRange => "band range is outside the axis",
            Self::SizeModel => "inserted bands must use the axis size model",
            Self::InvalidSize => "band sizes must be positive and finite",
            Self::Overflow => "the resulting size or band count exceeds the axis range",
        })
    }
}

impl std::error::Error for VirtualAxisError {}

impl VirtualAxis {
    /// A variable axis requires one size per band, including a partial final band.
    pub fn new(items: usize, lanes: usize, sizes: SizeModel) -> Option<Self> {
        if lanes == 0 {
            return None;
        }
        let bands = items.div_ceil(lanes);
        let (sizes, default_size) = match sizes {
            SizeModel::Uniform(size) => (SegmentTree::uniform(bands, size)?, Some(size)),
            SizeModel::Variable(tree) if tree.len() == bands => (tree, None),
            SizeModel::Variable(_) => return None,
        };
        Some(Self {
            items,
            lanes,
            sizes,
            default_size,
        })
    }

    /// Returns the logical item count, including items in a partial final band.
    pub fn item_count(&self) -> usize {
        self.items
    }

    /// Returns the number of bands after packing items into cross-axis lanes.
    pub fn band_count(&self) -> usize {
        self.items.div_ceil(self.lanes)
    }

    /// Returns the full main-axis extent of all bands.
    pub fn total_size(&self) -> f64 {
        self.sizes.total()
    }

    /// Returns the leading offset of a band, or the total extent past the end.
    pub fn prefix(&self, band: usize) -> f64 {
        self.sizes.prefix(band)
    }

    /// Finds the band containing the content offset, returning `band_count()` at or beyond the end.
    pub fn lookup(&self, offset: f64) -> usize {
        self.sizes.lookup(offset)
    }

    /// Chooses a scene origin for a logical scroll offset. Keep scrolling and lookups in
    /// `f64`, then subtract this origin from both the viewport and each realized edge
    /// before converting to layout or GPU coordinates.
    pub fn scene_origin(logical_scroll: f64) -> f64 {
        if logical_scroll.is_finite() && logical_scroll.abs() >= REBASE_THRESHOLD {
            (logical_scroll / SCENE_ORIGIN_SPAN).floor() * SCENE_ORIGIN_SPAN
        } else {
            0.0
        }
    }

    /// Returns the scene origin and the viewport offset in its local `f32` coordinate space.
    pub fn rebase_scroll(logical_scroll: f64) -> (f64, f32) {
        let origin = Self::scene_origin(logical_scroll);
        (origin, (logical_scroll - origin) as f32)
    }

    /// Projects a band's leading edge relative to an origin from [`Self::scene_origin`].
    pub fn local_prefix(&self, band: usize, scene_origin: f64) -> f32 {
        (self.prefix(band) - scene_origin) as f32
    }

    /// Returns the largest nonnegative scroll offset for the given viewport extent.
    pub fn scroll_limit(&self, viewport: f64) -> f64 {
        (self.total_size() - viewport.max(0.0)).max(0.0)
    }

    /// Returns the clamped offset to reveal an item's band with the requested alignment.
    /// An item index outside the axis returns `None`.
    pub fn scroll_to_index(
        &self,
        index: usize,
        align: ScrollAlign,
        offset: f64,
        viewport: f64,
    ) -> Option<f64> {
        self.scroll_to_index_with_insets(index, align, offset, viewport, [0.0; 2])
    }

    /// Reveals an item in the scrollable viewport after reserving leading and trailing
    /// space for sticky or frozen content. The offset is in the scrollable content's
    /// coordinate system and uses the original viewport's scroll limit.
    pub fn scroll_to_index_with_insets(
        &self,
        index: usize,
        align: ScrollAlign,
        offset: f64,
        viewport: f64,
        [leading, trailing]: [f64; 2],
    ) -> Option<f64> {
        if index >= self.items {
            return None;
        }
        self.scroll_to_band_with_insets(
            index / self.lanes,
            align,
            offset,
            viewport,
            leading,
            trailing,
        )
    }

    /// Reveals a band after accounting for fixed content at both viewport edges.
    /// The returned offset is already clamped to the axis limit, so callers can
    /// apply it as one scroll write without a second correction step.
    pub fn scroll_to_band_with_insets(
        &self,
        band: usize,
        align: ScrollAlign,
        offset: f64,
        viewport: f64,
        leading_inset: f64,
        trailing_inset: f64,
    ) -> Option<f64> {
        if band >= self.band_count() {
            return None;
        }
        let viewport = viewport.max(0.0);
        let leading = leading_inset.max(0.0).min(viewport);
        let trailing = trailing_inset.max(0.0).min((viewport - leading).max(0.0));
        let start = self.prefix(band) - leading;
        let end = self.prefix(band + 1) - (viewport - trailing);
        let limit = self.scroll_limit(viewport);
        let next = match align {
            ScrollAlign::Start => start,
            ScrollAlign::Center => start * 0.5 + end * 0.5,
            ScrollAlign::End => end,
            ScrollAlign::Nearest => offset.max(0.0).clamp(start.min(end), start.max(end)),
        };
        Some(next.clamp(0.0, limit))
    }

    /// Moves by signed multiples of the viewport extent, clamped to the scroll range.
    pub fn page_offset(&self, offset: f64, viewport: f64, pages: f64) -> f64 {
        let viewport = viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let offset = offset.max(0.0).min(limit);
        if limit == 0.0 || !pages.is_finite() {
            return offset;
        }
        (offset + viewport * pages).clamp(0.0, limit)
    }

    /// Samples the reading position before a resize or splice.
    pub fn begin_frame(&self, offset: f64, viewport: f64, anchor: ScrollAnchor) -> ScrollFrame {
        let original = if offset.is_finite() { offset } else { 0.0 };
        let viewport = viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let offset = original.clamp(0.0, limit);
        let band = self
            .band_count()
            .checked_sub(1)
            .map(|last| self.lookup(offset).min(last));
        ScrollFrame {
            original,
            viewport,
            band,
            within: (offset - self.prefix(band.unwrap_or(0))).max(0.0),
            // A viewport reports its offset in f32 even when the axis sums are f64.
            follow_end: anchor == ScrollAnchor::End
                && (offset == limit || offset == f64::from(limit as f32)),
        }
    }

    /// Measures a band and returns its size change. Invalid requests return `None`.
    pub fn resize(&mut self, band: usize, size: f64) -> Option<f64> {
        self.sizes.resize(band, size)
    }

    /// Adds the item capacity of the supplied bands after the existing items.
    pub fn append(&mut self, insert: BandInsert<'_>) -> Result<(), VirtualAxisError> {
        let end = self.band_count();
        self.replace_bands(end..end, insert)
    }

    /// Inserts whole bands at the start and shifts the captured reading position with its content.
    pub fn prepend(
        &mut self,
        insert: BandInsert<'_>,
        frame: &mut ScrollFrame,
    ) -> Result<(), VirtualAxisError> {
        self.splice(0..0, insert, frame)
    }

    /// Replaces whole bands and adjusts the captured reading position.
    pub fn splice(
        &mut self,
        range: Range<usize>,
        insert: BandInsert<'_>,
        frame: &mut ScrollFrame,
    ) -> Result<(), VirtualAxisError> {
        self.replace_bands(range.clone(), insert)?;
        if self.items == 0 {
            frame.band = None;
            frame.within = 0.0;
        } else if let Some(band) = frame.band {
            if band >= range.end {
                frame.band = Some(band - range.len() + insert.len());
            } else if band >= range.start {
                frame.band = Some(range.start.min(self.band_count() - 1));
                frame.within = 0.0;
            }
        }
        Ok(())
    }

    fn replace_bands(
        &mut self,
        range: Range<usize>,
        insert: BandInsert<'_>,
    ) -> Result<(), VirtualAxisError> {
        use VirtualAxisError::{BandRange, Overflow, SizeModel as Mismatch};

        if range.start > range.end || range.end > self.band_count() {
            return Err(BandRange);
        }
        let removed = self.items_at(range.end) - self.items_at(range.start);
        let items = insert
            .len()
            .checked_mul(self.lanes)
            .and_then(|added| (self.items - removed).checked_add(added))
            .ok_or(Overflow)?;
        let bands = items.div_ceil(self.lanes);
        let insert = match (self.default_size, insert) {
            (Some(size), BandInsert::Uniform(count)) => {
                SegmentTree::uniform(count, size).ok_or(Overflow)?
            }
            (None, BandInsert::Variable(sizes)) => SegmentTree::from_sizes(sizes.iter().copied())?,
            _ => return Err(Mismatch),
        };
        debug_assert_eq!(self.band_count() - range.len() + insert.len(), bands);
        self.sizes.replace(range, insert)?;
        self.items = items;
        Ok(())
    }

    /// Plans a half-open visible range, an overscanned range, and extra resident
    /// items. Overscan counts bands. Sticky header item indices must be sorted.
    pub fn plan(
        &self,
        frame: &ScrollFrame,
        overscan: usize,
        sticky_headers: &[usize],
        pinned_indices: &[usize],
    ) -> VirtualPlan {
        let mut plan = self.plan_with_pins(frame, overscan, sticky_headers, pinned_indices);
        plan.pinned_indices
            .retain(|index| !plan.window.contains(index));
        plan
    }

    fn plan_with_pins(
        &self,
        frame: &ScrollFrame,
        overscan: usize,
        sticky_headers: &[usize],
        pinned_indices: &[usize],
    ) -> VirtualPlan {
        let limit = self.scroll_limit(frame.viewport);
        let scroll = if frame.follow_end {
            limit
        } else {
            frame.band.map_or(0.0, |band| {
                let start = self.prefix(band);
                (start + frame.within)
                    .min(self.prefix(band.saturating_add(1)))
                    .min(limit)
            })
        };
        let first = self.lookup(scroll);
        let start = self.items_at(first);
        let end = (scroll + frame.viewport).min(self.total_size());
        let (visible, window, sticky) = if end > scroll {
            let last = self.lookup(end);
            let past = last.saturating_add(usize::from(self.prefix(last) < end));
            (
                start..self.items_at(past),
                self.items_at(first.saturating_sub(overscan))
                    ..self.items_at(past.saturating_add(overscan)),
                self.sticky(sticky_headers, first, scroll),
            )
        } else {
            (start..start, start..start, None)
        };
        let mut pinned_indices: Vec<_> = pinned_indices
            .iter()
            .copied()
            .chain(sticky.map(|header| header.index))
            .filter(|index| *index < self.items && !visible.contains(index))
            .collect();
        pinned_indices.sort_unstable();
        pinned_indices.dedup();
        VirtualPlan {
            visible,
            window,
            pinned_indices,
            sticky,
            scroll_offset: scroll,
            scroll_delta: scroll - frame.original,
        }
    }

    /// Plans the window without letting overscan compete with active pins.
    pub fn plan_budgeted(
        &self,
        frame: &ScrollFrame,
        overscan: usize,
        sticky_headers: &[usize],
        pinned_indices: &[usize],
        capacity: usize,
    ) -> Result<VirtualPlan, usize> {
        let mut plan = self.plan_with_pins(frame, overscan, sticky_headers, pinned_indices);
        plan.fit(capacity)?;
        Ok(plan)
    }

    fn sticky(&self, headers: &[usize], first: usize, scroll: f64) -> Option<StickyHeader> {
        let boundary = self.items_at(first.saturating_add(1));
        let next = headers.partition_point(|&index| index < boundary);
        let band = *headers.get(next.checked_sub(1)?)? / self.lanes;
        let index = headers[headers.partition_point(|&index| index < self.items_at(band))];
        let offset = headers
            .get(next)
            .filter(|&&index| index < self.items)
            .map_or(0.0, |next| {
                let size = self.prefix(band + 1) - self.prefix(band);
                (self.prefix(*next / self.lanes) - scroll - size).min(0.0)
            });
        Some(StickyHeader { index, offset })
    }

    fn items_at(&self, band: usize) -> usize {
        band.saturating_mul(self.lanes).min(self.items)
    }
}

/// Lifecycle of a retained row slot. Rebinding is where callers replace per-key content,
/// subscriptions, and transient state. Selection and other durable state stay keyed externally.
#[derive(Debug)]
pub enum PoolChange<'a, K> {
    /// Populate a slot for a new key or refresh a surviving key's slot.
    Bind {
        /// Logical key the node will represent.
        key: &'a K,
        /// Retained node assigned to the item.
        node: NodeId,
        /// Prior key when reusing the node, or the same key when refreshing it.
        previous: Option<&'a K>,
    },
    /// Release the previous item's state because its slot is leaving the pool.
    Remove {
        /// Logical key bound before removal.
        key: &'a K,
        /// Node that is being discarded or has already retired.
        node: NodeId,
    },
}

/// The binding of a physical [`NodePool`] slot when deferred work was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeSlotToken(OccupantId);

impl NodeSlotToken {
    /// Returns the captured occupant generation, which changes when the node is recycled.
    pub fn generation(self) -> u64 {
        self.0.epoch.get()
    }

    /// Returns the captured tree, node, and occupant epoch.
    pub fn occupant(self) -> OccupantId {
        self.0
    }
}

#[derive(Debug, Clone, Copy)]
struct NodeSlot {
    node: NodeId,
    epoch: OccupantEpoch,
}

/// Owns the row slots for one tree. The caller attaches and lays out slots under its container.
#[derive(Debug)]
pub struct NodePool<K> {
    live: HashMap<K, NodeSlot>,
    incoming: HashMap<K, usize>,
    ordered: Vec<Option<K>>,
    spare: Vec<(K, NodeSlot)>,
    tree: Option<TreeId>,
    revision: Option<u64>,
}

impl<K> Default for NodePool<K> {
    fn default() -> Self {
        Self {
            live: HashMap::new(),
            incoming: HashMap::new(),
            ordered: Vec::new(),
            spare: Vec::new(),
            tree: None,
            revision: None,
        }
    }
}

impl<K: Eq + Hash> NodePool<K> {
    /// Returns the number of currently assigned slots.
    pub fn len(&self) -> usize {
        self.live.len()
    }

    /// Reports whether the pool has any assigned slots.
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// Looks up a key's current node. Use a slot token to validate deferred work.
    pub fn get(&self, key: &K) -> Option<NodeId> {
        Some(self.live.get(key)?.node)
    }

    /// Iterates the assigned nodes in unspecified order.
    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.slots().map(|(_, node)| node)
    }

    /// Iterates all settled slot bindings. Reconciliation removes unused nodes.
    pub fn slots(&self) -> impl Iterator<Item = (&K, NodeId)> + '_ {
        self.live.iter().map(|(key, slot)| (key, slot.node))
    }

    /// Capture this with the logical key when scheduling dwell, edits, or a deferred drop.
    pub fn slot_token(&self, key: &K) -> Option<NodeSlotToken> {
        let slot = self.live.get(key)?;
        Some(NodeSlotToken(OccupantId {
            tree: self.tree?,
            node: slot.node,
            epoch: slot.epoch,
        }))
    }

    /// Returns the still-live node for a captured binding. For work spanning multiple
    /// slots, resolve each endpoint before applying any effects.
    pub fn resolve_slot(&self, tree: &UiTree, key: &K, token: NodeSlotToken) -> Option<NodeId> {
        (self.slot_token(key) == Some(token) && token.0.is_live_in(tree)).then_some(token.0.node)
    }

    /// Publishes the role and set position of a resident item and returns its node.
    /// Pass the zero-based index and full parent count after reconciling, including for
    /// surviving keys. Use `None` for slots outside that set, such as list headers.
    /// The caller publishes the parent count on the container's `size_of_set`.
    /// For a slot that itself contains a collection, `child_count` is its full size.
    pub fn set_item_semantics(
        &self,
        tree: &mut UiTree,
        key: &K,
        role: SemanticsRole,
        position: Option<(usize, usize)>,
        child_count: Option<usize>,
    ) -> Option<NodeId> {
        if self.tree != Some(tree.id()) {
            return None;
        }
        let node = self.get(key).filter(|&node| tree.kind(node).is_some())?;
        let position = position
            .filter(|&(index, parent_count)| index < parent_count)
            .map(|(index, _)| index + 1);
        let current = tree.authored_semantics(node);
        if !current.is_some_and(|sem| {
            (sem.role, sem.position_in_set, sem.size_of_set) == (role, position, child_count)
        }) {
            let mut sem = current.cloned().unwrap_or_default();
            sem.role = role;
            sem.position_in_set = position;
            sem.size_of_set = child_count;
            tree.node_mut(node)
                .and_then(|mut node| node.set_semantics(Some(sem)))
                .unwrap_or_default();
        }
        Some(node)
    }

    /// Keeps surviving keys, recycles leaving slots, then removes excess slots from the tree.
    /// New keys bind in order of first occurrence. A surviving key retains its content,
    /// even if the pool was previously reconciled with a different factory. If the
    /// tree has retired a surviving slot, the pool binds it again with its new occupant.
    pub fn reconcile(
        &mut self,
        tree: &mut UiTree,
        keys: impl IntoIterator<Item = K>,
        change: impl FnMut(&mut UiTree, PoolChange<'_, K>),
    ) {
        if !self.use_tree(tree) {
            return;
        }
        self.reconcile_slots(tree, keys, false, change);
    }

    /// A changed revision refreshes surviving keys with `previous == Some(key)`,
    /// without retiring their slot, input session, or accessibility identity.
    /// Retirement by the tree also rebinds a surviving key at the same revision.
    pub fn reconcile_revision(
        &mut self,
        tree: &mut UiTree,
        keys: impl IntoIterator<Item = K>,
        revision: u64,
        change: impl FnMut(&mut UiTree, PoolChange<'_, K>),
    ) {
        if !self.use_tree(tree) {
            return;
        }
        let refresh = self.revision.replace(revision) != Some(revision);
        self.reconcile_slots(tree, keys, refresh, change);
    }

    fn use_tree(&mut self, tree: &UiTree) -> bool {
        *self.tree.get_or_insert(tree.id()) == tree.id()
    }

    fn reconcile_slots(
        &mut self,
        tree: &mut UiTree,
        keys: impl IntoIterator<Item = K>,
        refresh: bool,
        mut change: impl FnMut(&mut UiTree, PoolChange<'_, K>),
    ) {
        for key in keys {
            self.incoming.entry(key).or_insert_with(|| {
                let index = self.ordered.len();
                self.ordered.push(None);
                index
            });
        }
        let leaving = self.live.extract_if(|key, slot| {
            let Some(epoch) = tree.occupant_epoch(slot.node) else {
                return true;
            };
            if self.incoming.remove(key).is_none() {
                return true;
            }
            if refresh || slot.epoch != epoch {
                slot.epoch = epoch;
                change(
                    tree,
                    PoolChange::Bind {
                        key,
                        node: slot.node,
                        previous: Some(key),
                    },
                );
            }
            false
        });
        self.spare.extend(leaving);
        self.spare.retain(|(key, slot)| {
            let node = slot.node;
            let exists = tree.kind(node).is_some();
            if tree
                .occupant_epoch(node)
                .is_some_and(|epoch| epoch.get() < u64::MAX)
            {
                return true;
            }
            change(tree, PoolChange::Remove { key, node });
            if exists {
                let _ = tree.remove_subtree(node);
            }
            false
        });
        tree.reset_interactive_subtrees(self.spare.iter().map(|(_, slot)| slot.node));
        for (key, index) in self.incoming.drain() {
            self.ordered[index] = Some(key);
        }
        for key in self.ordered.drain(..).flatten() {
            let (previous, slot) = match self.spare.pop() {
                Some((old, slot)) => match tree.retire_occupant(slot.node) {
                    Some(epoch) => (Some(old), NodeSlot { epoch, ..slot }),
                    None => {
                        change(
                            tree,
                            PoolChange::Remove {
                                key: &old,
                                node: slot.node,
                            },
                        );
                        (None, NodeSlot::spawn(tree))
                    }
                },
                None => (None, NodeSlot::spawn(tree)),
            };
            change(
                tree,
                PoolChange::Bind {
                    key: &key,
                    node: slot.node,
                    previous: previous.as_ref(),
                },
            );
            self.live.insert(key, slot);
        }
        for (key, slot) in self.spare.drain(..) {
            let node = slot.node;
            change(tree, PoolChange::Remove { key: &key, node });
            let _ = tree.remove_subtree(node);
        }
    }
}

impl NodeSlot {
    fn spawn(tree: &mut UiTree) -> Self {
        Self {
            node: tree.spawn(NodeKind::Box, NodeStyle::default()),
            epoch: OccupantEpoch::INITIAL,
        }
    }
}
