use core::num::NonZeroU32;

use super::{
    CALC_POOL_INDEX_MASK, LayoutNodeFlags, TokenSchemaId, TokenSlotId, css_clamp,
    finite_non_negative, finite_or_zero, resolve_definite_border_box,
};
use crate::{
    Direction,
    layout::{GridMax, GridMin, Length, TrackSize},
};

/// Four-byte sizing slot for an axis. The high nibble identifies the payload.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CompactAxisSizing(pub u32);

impl CompactAxisSizing {
    /// Omitted sizing, eligible for stretch.
    pub const TAG_AUTO: u8 = 0;
    /// Intrinsic fit.
    pub const TAG_FIT: u8 = 1;
    /// Width supplied by the active split scope.
    pub const TAG_SPLIT_LEAD: u8 = 2;
    /// Logical pixels.
    pub const TAG_PX: u8 = 3;
    /// Density-independent pixels.
    pub const TAG_DP: u8 = 4;
    /// Root-font units.
    pub const TAG_REM: u8 = 5;
    /// Percentage of the parent's size.
    pub const TAG_PERCENT: u8 = 6;
    /// Fractional sizing.
    pub const TAG_FR: u8 = 7;
    /// Intrinsic sizing with flex growth.
    pub const TAG_FLEX_FIT: u8 = 8;
    /// Direct length token.
    pub const TAG_TOKEN: u8 = 9;
    /// Pooled sizing expression.
    pub const TAG_POOL: u8 = 10;
    /// Flag for a mount-local dynamic sizing slot.
    pub const POOL_DYNAMIC_BIT: u32 = 1 << 27;
    /// Mask of the 27-bit sizing pool index.
    pub const POOL_INDEX_MASK: u32 = CALC_POOL_INDEX_MASK;

    /// Packs a finite non-negative numeric payload, discarding three low mantissa bits.
    pub fn pack_f28(tag: u8, value: f32) -> Self {
        let value = finite_non_negative(value);
        let bits = if value > 0.0 { value.to_bits() } else { 0 };
        Self((u32::from(tag) << 28) | (bits >> 3))
    }

    /// Reads the numeric payload of a slot with a numeric tag, clamping non-finite or negative bits to zero.
    pub const fn unpack_f28(self) -> f32 {
        let bits = (self.0 & 0x0FFF_FFFF) << 3;
        if (bits & 0x7F80_0000) == 0x7F80_0000 || (bits & 0x8000_0000) != 0 {
            0.0
        } else {
            f32::from_bits(bits)
        }
    }

    /// Encodes a direct length token reference.
    pub const fn from_token(schema: TokenSchemaId, slot: TokenSlotId) -> Self {
        Self(((Self::TAG_TOKEN as u32) << 28) | ((schema.0 as u32) << 16) | slot.0 as u32)
    }

    /// Encodes an index into the static or dynamic sizing pools.
    pub const fn from_pool(index: u32, dynamic: bool) -> Self {
        Self(
            ((Self::TAG_POOL as u32) << 28)
                | ((dynamic as u32) << 27)
                | (index & Self::POOL_INDEX_MASK),
        )
    }

    /// Reads the high-nibble sizing tag.
    pub const fn tag(self) -> u8 {
        (self.0 >> 28) as u8
    }

    /// Reads the schema and slot of a direct token reference.
    pub const fn token_slot(self) -> Option<(TokenSchemaId, TokenSlotId)> {
        if self.tag() == Self::TAG_TOKEN {
            Some((
                TokenSchemaId((self.0 >> 16) as u8),
                TokenSlotId(self.0 as u16),
            ))
        } else {
            None
        }
    }

    /// Reads the dynamic-slot flag and index of a pooled sizing slot.
    pub const fn pool_slot(self) -> (bool, usize) {
        (
            self.0 & Self::POOL_DYNAMIC_BIT != 0,
            (self.0 & Self::POOL_INDEX_MASK) as usize,
        )
    }
}

/// Lossless alternative to packing two numeric axis slots per node. Tags and payloads occupy
/// separate columns. Numeric payloads use the full `f32::to_bits` representation.
#[derive(Debug, Default)]
pub struct AxisSizingColumns {
    tags: Vec<[u8; 2]>,
    payloads: Vec<[u32; 2]>,
}

impl AxisSizingColumns {
    /// Appends the horizontal and vertical slots together and returns their row index.
    pub fn push(&mut self, tags: [u8; 2], payloads: [u32; 2]) -> Option<u32> {
        let index = u32::try_from(self.tags.len()).ok()?;
        self.tags.try_reserve(1).ok()?;
        self.payloads.try_reserve(1).ok()?;
        self.tags.push(tags);
        self.payloads.push(payloads);
        Some(index)
    }

    pub(crate) fn set_retained(&mut self, index: u32, tags: [u8; 2], payloads: [u32; 2]) {
        let len = index as usize + 1;
        if self.tags.len() < len {
            self.tags.resize(len, [u8::MAX; 2]);
            self.payloads.resize(len, [0; 2]);
        }
        self.set(index, tags, payloads);
    }

    /// Returns the tags and exact payload bits for both axes.
    pub fn get(&self, index: u32) -> Option<([u8; 2], [u32; 2])> {
        Some((
            *self.tags.get(index as usize)?,
            *self.payloads.get(index as usize)?,
        ))
    }

    /// Replaces the two slots at an existing row in place.
    pub fn set(&mut self, index: u32, tags: [u8; 2], payloads: [u32; 2]) -> bool {
        let (Some(old_tags), Some(old_payloads)) = (
            self.tags.get_mut(index as usize),
            self.payloads.get_mut(index as usize),
        ) else {
            return false;
        };
        *old_tags = tags;
        *old_payloads = payloads;
        true
    }
}

/// The resolved sizing of one logical axis, including any bounds on that axis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum AxisSizing {
    /// Omitted size. A stretching parent may supply the size.
    #[default]
    Auto,
    /// Fills the available axis with a unit fractional share.
    Fill,
    /// A fixed resolved length.
    Fixed(Length),
    /// A percentage of the containing axis.
    Percent(f32),
    /// A CSS-ordered single-slot clamp.
    Clamp {
        /// Lower bound.
        min: Length,
        /// Preferred value.
        value: Length,
        /// Upper bound.
        max: Length,
    },
    /// A calculated length expression.
    Calc(Length),
    /// A definite length or a percentage of the containing size.
    Length(Length),
    /// Hugs the intrinsic content size.
    Fit,
    /// Takes a weighted fraction of the available size.
    Fr(f32),
    /// Uses the resolved split lead width.
    SplitLead,
    /// A fractional size with bounds in the same authored slot.
    ClampFr {
        /// Lower bound.
        min: Length,
        /// Fractional weight.
        fr: f32,
        /// Upper bound, when finite.
        max: Option<Length>,
    },
    /// An intrinsic size with bounds.
    BoundedFit {
        /// Lower bound.
        min: Length,
        /// Upper bound, when finite.
        max: Option<Length>,
    },
    /// Intrinsic fit that can shrink to the available width.
    ShrinkableFit {
        /// Lower bound.
        min: Length,
    },
    /// A preferred length with lower and upper bounds.
    ClampLength {
        /// Lower bound.
        min: Length,
        /// Preferred length.
        pref: Length,
        /// Upper bound.
        max: Length,
    },
    /// Intrinsic flex basis with weighted growth on a flex main axis.
    FlexFit(f32),
}

/// Container layout governing its effective children's sizing and placement.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContainerTopology {
    /// A single grid cell with at most one flow child.
    #[default]
    Frame,
    /// Horizontal flex layout.
    Row,
    /// Vertical flex layout.
    Col,
    /// Wrapping flex layout whose axis is selected by the node-local direction.
    Flow,
    /// An explicit grid.
    Grid,
    /// A single grid cell overlaying its children.
    Stack,
}

/// Whether a retained node generates a box during layout.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DisplayMode {
    /// Use the node's selected container topology.
    #[default]
    Auto,
    /// Remove the node and its descendants from layout.
    None,
    /// Hoist the node's children into its effective layout parent.
    Contents,
}

/// Intrinsic `auto` track which stretches when the grid has extra space.
pub const AUTO_TRACK_SLICE: &[TrackSize] = &[TrackSize {
    min: GridMin::Length(Length::Auto),
    max: GridMax::Length(Length::Auto),
}];

/// Intrinsic fit track with a zero minimum and an automatic maximum.
pub const CLAMPED_FIT_TRACK_SLICE: &[TrackSize] = &[TrackSize {
    min: GridMin::Length(Length::Px(0.0)),
    max: GridMax::Length(Length::Auto),
}];

/// CSS `1fr` with an automatic minimum.
pub const FR1_TRACK_SLICE: &[TrackSize] = &[TrackSize {
    min: GridMin::Length(Length::Auto),
    max: GridMax::Fraction(1.0),
}];

/// A `1fr` track with a zero minimum, equivalent to CSS `minmax(0, 1fr)`.
pub const MINMAX_ZERO_FR1_TRACK_SLICE: &[TrackSize] = &[TrackSize {
    min: GridMin::Length(Length::Px(0.0)),
    max: GridMax::Fraction(1.0),
}];

/// Selects the static track for a frame or stack axis based on how that axis gets its size.
pub fn single_cell_track(
    sizing: AxisSizing,
    parent_axis_is_extrinsic: bool,
    stretched: bool,
    derived_by_aspect_ratio: bool,
) -> &'static [TrackSize] {
    use AxisSizing::*;
    let extrinsic = match sizing {
        SplitLead => return MINMAX_ZERO_FR1_TRACK_SLICE,
        Fixed(length) | Calc(length) | Length(length) if !has_percent(length) => {
            return MINMAX_ZERO_FR1_TRACK_SLICE;
        }
        Fixed(length) | Calc(length) | Length(length) => {
            parent_axis_is_extrinsic || !has_percent(length)
        }
        Percent(_) => parent_axis_is_extrinsic,
        Clamp { min, value, max } => {
            parent_axis_is_extrinsic || ![min, value, max].into_iter().any(has_percent)
        }
        Fill => parent_axis_is_extrinsic,
        Auto if derived_by_aspect_ratio => true,
        ClampLength { min, pref, max } => {
            parent_axis_is_extrinsic || ![min, pref, max].into_iter().any(has_percent)
        }
        Fr(_) | ClampFr { .. } => parent_axis_is_extrinsic,
        Auto if stretched => parent_axis_is_extrinsic,
        Auto | Fit | FlexFit(_) | BoundedFit { max: None, .. } => return AUTO_TRACK_SLICE,
        ShrinkableFit { .. } | BoundedFit { max: Some(_), .. } => false,
    };
    if extrinsic {
        MINMAX_ZERO_FR1_TRACK_SLICE
    } else {
        CLAMPED_FIT_TRACK_SLICE
    }
}

fn has_percent(length: Length) -> bool {
    // A legacy calc handle can include a percentage. The linking pass can classify it as
    // extrinsic by providing an already resolved length.
    matches!(length, Length::Percent(_) | Length::Calc(_))
}

impl AxisSizing {
    pub(crate) fn lengths(self) -> impl Iterator<Item = Length> {
        use AxisSizing::*;
        match self {
            Fixed(length) | Length(length) | Calc(length) => [Some(length), None, None],
            Clamp { min, value, max }
            | ClampLength {
                min,
                pref: value,
                max,
            } => [Some(min), Some(value), Some(max)],
            BoundedFit { min, max } | ClampFr { min, max, .. } => [Some(min), max, None],
            ShrinkableFit { min } => [Some(min), None, None],
            Auto | Fill | Fit | Fr(_) | Percent(_) | SplitLead | FlexFit(_) => [None; 3],
        }
        .into_iter()
        .flatten()
    }

    pub(crate) fn is_fractional(self) -> bool {
        matches!(self, Self::Fill | Self::Fr(_) | Self::ClampFr { .. })
    }

    pub(crate) fn is_extrinsic(self, parent: bool, has_percent: impl Fn(Length) -> bool) -> bool {
        use AxisSizing::*;
        match self {
            SplitLead => true,
            Fixed(_) | Length(_) | Calc(_) | Clamp { .. } | ClampLength { .. } => {
                parent || !self.lengths().any(has_percent)
            }
            Percent(_) | Fill | Fr(_) | ClampFr { .. } => parent,
            Auto | Fit | FlexFit(_) | BoundedFit { .. } | ShrinkableFit { .. } => false,
        }
    }
}

pub(crate) fn project_axis_to_taffy(
    axis: LayoutAxis,
    sizing: AxisSizing,
    main_axis: Option<LayoutAxis>,
    parent_stretches: bool,
    resolve_len: impl Fn(Length) -> taffy::LengthPercentageAuto,
    out: &mut taffy::Style,
) {
    use AxisSizing::*;
    use taffy::{AlignSelf, Dimension, LengthPercentageAuto};
    let main = main_axis == Some(axis);
    let auto = LengthPercentageAuto::auto();
    let zero = LengthPercentageAuto::length(0.0);
    let (min, preferred, max) = match sizing {
        Fixed(length) | Length(length) | Calc(length) => (auto, resolve_len(length), auto),
        Percent(percent) => (
            auto,
            resolve_len(crate::layout::Length::Percent(percent)),
            auto,
        ),
        Clamp { min, value, max }
        | ClampLength {
            min,
            pref: value,
            max,
        } => (resolve_len(min), resolve_len(value), resolve_len(max)),
        BoundedFit { min, max } | ClampFr { min, max, .. } => (
            resolve_len(min),
            auto,
            max.map(&resolve_len).unwrap_or(auto),
        ),
        ShrinkableFit { min } => (
            resolve_len(min),
            auto,
            if main {
                auto
            } else {
                LengthPercentageAuto::percent(1.0)
            },
        ),
        Fill | Fr(_) => (zero, auto, auto),
        Auto | Fit | SplitLead | FlexFit(_) => (auto, auto, auto),
    };
    let (min_size, size, max_size) = match axis {
        LayoutAxis::X => (
            &mut out.min_size.width,
            &mut out.size.width,
            &mut out.max_size.width,
        ),
        LayoutAxis::Y => (
            &mut out.min_size.height,
            &mut out.size.height,
            &mut out.max_size.height,
        ),
    };
    (*min_size, *size, *max_size) = (min, Dimension::from(preferred), max);
    if main {
        (out.flex_grow, out.flex_shrink, out.flex_basis) = match sizing {
            Fill => (1.0, 1.0, Dimension::length(0.0)),
            Fr(weight) | ClampFr { fr: weight, .. } => {
                (finite_non_negative(weight), 1.0, Dimension::length(0.0))
            }
            FlexFit(weight) => (finite_non_negative(weight), 1.0, Dimension::auto()),
            ShrinkableFit { .. } | Auto => (0.0, 1.0, Dimension::auto()),
            _ => (0.0, 0.0, Dimension::auto()),
        };
    } else {
        let align = if main_axis.is_none() && axis == LayoutAxis::X {
            &mut out.justify_self
        } else {
            &mut out.align_self
        };
        if sizing.is_fractional() {
            *align = Some(AlignSelf::STRETCH);
        } else if matches!(sizing, Fit | BoundedFit { .. } | ShrinkableFit { .. })
            && parent_stretches
            && align.is_none_or(|value| value == AlignSelf::NORMAL)
        {
            *align = Some(AlignSelf::START);
        }
    }
}

/// Physical placement of a flow child in a frame or stack's single grid cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellPlacement {
    /// One-based grid row.
    pub row: u16,
    /// One-based grid column.
    pub column: u16,
    /// Physical left relative inset.
    pub left: Option<Length>,
    /// Physical right relative inset. The solver subtracts it from the horizontal position.
    pub right: Option<Length>,
    /// Physical top relative inset.
    pub top: Option<Length>,
}

impl CellPlacement {
    /// Returns whether the child needs relative positioning to apply an inset.
    pub const fn is_relative(self) -> bool {
        self.left.is_some() || self.right.is_some() || self.top.is_some()
    }
}

/// Places a frame or stack child in cell `(1, 1)` and maps logical offsets to physical insets.
/// Positive inline offsets in RTL move left through the solver's native right inset rule.
pub fn finalize_child_placement(
    parent: ContainerTopology,
    parent_direction: Direction,
    offset_x: Option<Length>,
    offset_y: Option<Length>,
) -> Option<CellPlacement> {
    if !matches!(parent, ContainerTopology::Frame | ContainerTopology::Stack) {
        return None;
    }
    let offset_x = offset_x.filter(|offset| offset.is_finite());
    let (left, right) = if parent_direction.is_rtl() {
        (None, offset_x)
    } else {
        (offset_x, None)
    };
    Some(CellPlacement {
        row: 1,
        column: 1,
        left,
        right,
        top: offset_y.filter(|offset| offset.is_finite()),
    })
}

/// Axis of a box's physical dimensions or available space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayoutAxis {
    /// Width or horizontal space.
    #[default]
    X,
    /// Height or vertical space.
    Y,
}

/// Inputs for deriving an automatic aspect-ratio axis at layout entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AspectRatioSizing {
    /// Width divided by height.
    pub ratio: Option<f32>,
    /// Extrinsic axis from which the automatic axis is derived.
    pub external_axis: LayoutAxis,
    /// Whether flex layout has yet to assign its fractional main-axis allocation.
    pub pending_flex_main_fraction: bool,
    /// Preferred border-box dimension for the extrinsic axis.
    pub preferred_external: Option<f32>,
    /// Minimum extrinsic border-box dimension.
    pub min_external: f32,
    /// Maximum extrinsic border-box dimension, which can be infinite.
    pub max_external: f32,
    /// Padding and border floor on the extrinsic axis.
    pub padding_border_external: f32,
    /// Padding and border floor on the automatic axis.
    pub padding_border_auto: f32,
}

impl Default for AspectRatioSizing {
    fn default() -> Self {
        Self {
            ratio: None,
            external_axis: LayoutAxis::X,
            pending_flex_main_fraction: false,
            preferred_external: None,
            min_external: 0.0,
            max_external: f32::INFINITY,
            padding_border_external: 0.0,
            padding_border_auto: 0.0,
        }
    }
}

/// Locks both border-box dimensions when one axis is derived from a definite aspect-ratio basis.
/// An inset floor on the automatic axis then leaves the extrinsic axis at its original size.
/// The available dimensions are margin-exclusive and ordered `[width, height]`.
pub fn derive_aspect_ratio_known_dimensions(
    sizing: AspectRatioSizing,
    available_border: [Option<f32>; 2],
    known_dimensions: &mut [Option<f32>; 2],
) {
    let Some(ratio) = sizing.ratio.filter(|r| r.is_finite() && *r > 0.0) else {
        return;
    };
    let (external, auto) = match sizing.external_axis {
        LayoutAxis::X => (0, 1),
        LayoutAxis::Y => (1, 0),
    };
    if known_dimensions[auto].is_some_and(f32::is_finite) {
        return;
    }
    known_dimensions[auto] = None;
    let known = known_dimensions[external].filter(|v| v.is_finite());
    let preferred = sizing.preferred_external.filter(|v| v.is_finite());
    let available = available_border[external].filter(|v| v.is_finite());
    if known.is_none() && (sizing.pending_flex_main_fraction || preferred.or(available).is_none()) {
        return;
    }
    let external_px = resolve_definite_border_box(
        known,
        preferred,
        available.unwrap_or(f32::INFINITY),
        sizing.min_external,
        sizing.max_external,
    )
    .max(finite_non_negative(sizing.padding_border_external));
    let derived_px = match sizing.external_axis {
        LayoutAxis::X => external_px / ratio,
        LayoutAxis::Y => external_px * ratio,
    }
    .max(finite_non_negative(sizing.padding_border_auto));
    if derived_px.is_finite() {
        known_dimensions[external] = Some(external_px);
        known_dimensions[auto] = Some(derived_px);
    }
}

/// Resolved inline split constraints, all in logical pixels except the proportional target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitScopeConfig {
    /// Fraction of the scope's content width before clamping.
    pub ratio: f32,
    /// Lower bound for the split position.
    pub min_split: f32,
    /// Upper bound for the split position.
    pub max_split: f32,
    /// Minimum width reserved for the trailing field.
    pub min_field: f32,
    /// Minimum allowed width of each split lead.
    pub leaf_min: f32,
}

/// Stack-local split geometry carried down a scope's layout spine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitScopeFrame {
    x_split: f32,
    leaf_min: f32,
    delta_x: f32,
}

impl SplitScopeFrame {
    /// Removes padding, border, and scrollbar gutter from the resolved border-box width.
    pub fn resolve_content_box_width(
        border_box: f32,
        padding: f32,
        border: f32,
        gutter: f32,
    ) -> f32 {
        (finite_non_negative(border_box)
            - finite_non_negative(padding)
            - finite_non_negative(border)
            - finite_non_negative(gutter))
        .max(0.0)
    }

    /// Starts a new scope at the clamped split position in its content box.
    pub fn enter(content_width: f32, config: SplitScopeConfig) -> Self {
        let content_width = finite_non_negative(content_width);
        let max = css_clamp(
            0.0,
            config.max_split,
            (content_width - finite_non_negative(config.min_field)).max(0.0),
        );
        let min = css_clamp(0.0, config.min_split, max);
        let x_split = css_clamp(min, content_width * finite_or_zero(config.ratio), max);
        Self {
            x_split,
            leaf_min: finite_non_negative(config.leaf_min),
            delta_x: 0.0,
        }
    }

    /// Advances the split frame by a child's logical leading margin, padding, and border.
    pub fn descend(self, inline_start_inset: f32) -> Self {
        Self {
            delta_x: (self.delta_x + finite_or_zero(inline_start_inset)).clamp(-f32::MAX, f32::MAX),
            ..self
        }
    }

    fn remaining(self) -> f32 {
        (self.x_split - self.delta_x).min(f32::MAX)
    }

    /// Resolves a lead width before entering the parent solver. The offset includes the lead's
    /// own start margin and any fixed preceding siblings and gaps in a row.
    pub fn resolve_lead_width(self, inline_prefix: f32) -> f32 {
        let total_offset =
            (self.delta_x + finite_or_zero(inline_prefix)).clamp(-f32::MAX, f32::MAX);
        (self.x_split - total_offset)
            .min(f32::MAX)
            .max(self.leaf_min)
    }

    fn stamp(self) -> [u32; 2] {
        [self.remaining().to_bits(), self.leaf_min.to_bits()]
    }
}

const NO_SPLIT_FRAME: [u32; 2] = [f32::NAN.to_bits(); 2];

/// Two lossless cache stamp words per split spine node. A node's optional `NonZeroU32`
/// handle occupies four bytes and is assigned at mount time.
#[derive(Debug, Default)]
pub struct SplitCachePool {
    stamps: Vec<[u32; 2]>,
}

impl SplitCachePool {
    /// Reserves a stamp in this mount's pool.
    pub fn allocate(&mut self) -> Option<NonZeroU32> {
        let index = u32::try_from(self.stamps.len()).ok()?.checked_add(1)?;
        self.stamps.try_reserve(1).ok()?;
        self.stamps.push(NO_SPLIT_FRAME);
        NonZeroU32::new(index)
    }

    /// Clears a spine node's solver cache when the active split geometry changes or disappears.
    /// Run this before looking up a cached layout or consulting a split child's projected width.
    /// A missing stamp forces invalidation while a split frame is active.
    pub fn sync_child(
        &mut self,
        slot: Option<NonZeroU32>,
        frame: Option<SplitScopeFrame>,
        clear: impl FnOnce(),
    ) -> bool {
        let stamp = frame.map_or(NO_SPLIT_FRAME, SplitScopeFrame::stamp);
        let cached = slot.and_then(|id| self.stamps.get_mut(id.get() as usize - 1));
        if let Some(cached) = cached {
            if *cached == stamp {
                return false;
            }
            *cached = stamp;
        } else if frame.is_none() {
            return false;
        }
        clear();
        true
    }

    /// Invalidates a split root before any of the solver's speculative cache slots can hit.
    /// The root supplies its own frame with a zero inline origin.
    pub fn sync_scope_root(
        &mut self,
        flags: LayoutNodeFlags,
        slot: Option<NonZeroU32>,
        own_frame: SplitScopeFrame,
        clear: impl FnOnce(),
    ) -> bool {
        flags.contains(LayoutNodeFlags::IS_SPLIT_SCOPE_ROOT)
            && self.sync_child(slot, Some(own_frame), clear)
    }
}

/// Identifies one snapshot within its owning exit queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExitSnapshotId(u64);

#[derive(Debug)]
struct ExitSnapshot<T> {
    id: ExitSnapshotId,
    remaining_tracks: u32,
    resources: T,
}

/// Holds frozen exit presentations and their resource leases until their last track settles.
#[derive(Debug)]
pub struct ExitingSnapshotQueue<T> {
    next_id: u64,
    limit: usize,
    entries: Vec<ExitSnapshot<T>>,
}

impl<T> Default for ExitingSnapshotQueue<T> {
    fn default() -> Self {
        Self {
            next_id: 0,
            limit: usize::MAX,
            entries: Vec::new(),
        }
    }
}

impl<T> ExitingSnapshotQueue<T> {
    /// Preallocates a bounded queue for a mount's maximum concurrent exit presentations.
    pub fn with_limit(limit: usize) -> Option<Self> {
        let mut queue = Self {
            limit,
            ..Self::default()
        };
        queue.entries.try_reserve_exact(limit).ok()?;
        Some(queue)
    }

    /// Retains an exit presentation and its initial active track count. On failure, returns the
    /// resources to the caller so it can keep ownership of the presentation.
    pub fn push(&mut self, resources: T, active_tracks: u32) -> Result<ExitSnapshotId, T> {
        let Some(next_id) = self.next_id.checked_add(1) else {
            return Err(resources);
        };
        if self.entries.len() >= self.limit || self.entries.try_reserve(1).is_err() {
            return Err(resources);
        }
        self.next_id = next_id;
        let id = ExitSnapshotId(next_id);
        self.entries.push(ExitSnapshot {
            id,
            remaining_tracks: active_tracks,
            resources,
        });
        Ok(id)
    }

    /// Reports the authoritative number of active tracks. Duplicates and older reports cannot
    /// advance or reopen an exit. A new exit receives a fresh ID.
    pub fn set_remaining_tracks(&mut self, id: ExitSnapshotId, remaining: u32) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        if remaining >= entry.remaining_tracks {
            return false;
        }
        entry.remaining_tracks = remaining;
        true
    }

    /// Borrows the snapshots in insertion order for isolated paint extraction.
    pub fn snapshots(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|entry| &entry.resources)
    }

    /// Yields settled snapshots for reclamation at the next frame preparation.
    pub fn reclaim_finished(&mut self) -> impl Iterator<Item = T> + '_ {
        self.reclaim_finished_with_ids()
            .map(|(_, resources)| resources)
    }

    pub(crate) fn reclaim_finished_with_ids(
        &mut self,
    ) -> impl Iterator<Item = (ExitSnapshotId, T)> + '_ {
        self.entries
            .extract_if(.., |entry| entry.remaining_tracks == 0)
            .map(|entry| (entry.id, entry.resources))
    }

    pub(crate) fn retain(&mut self, mut live: impl FnMut(ExitSnapshotId, &T) -> bool) {
        self.entries
            .retain(|entry| live(entry.id, &entry.resources));
    }
}

/// Live resources that can grow after a Mod mount, or the corresponding mount limits.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ModRuntimeUsage {
    /// Allocated offscreen layers, including live exit presentations.
    pub offscreen_layers: u32,
    /// Allocated dynamic RGBA slots.
    pub dynamic_ink_slots: u32,
    /// Allocated dynamic gradient slots.
    pub dynamic_gradient_slots: u32,
    /// Allocated dynamic clamp and calc slots.
    pub dynamic_clamp_calc_slots: u32,
    /// Active animation tracks.
    pub total_anim_tracks: u32,
    /// Bytes charged to the font atlas.
    pub font_atlas_bytes: u64,
    /// Bytes charged to the texture atlas.
    pub texture_atlas_bytes: u64,
}

impl ModRuntimeUsage {
    /// Tests every live-resource ceiling. Usage equal to its limit is admitted.
    pub const fn fits_within(self, limits: Self) -> bool {
        self.offscreen_layers <= limits.offscreen_layers
            && self.dynamic_ink_slots <= limits.dynamic_ink_slots
            && self.dynamic_gradient_slots <= limits.dynamic_gradient_slots
            && self.dynamic_clamp_calc_slots <= limits.dynamic_clamp_calc_slots
            && self.total_anim_tracks <= limits.total_anim_tracks
            && self.font_atlas_bytes <= limits.font_atlas_bytes
            && self.texture_atlas_bytes <= limits.texture_atlas_bytes
    }
}

/// State of a mounted Mod's runtime resource admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModRuntimeState {
    /// The Mod is within its live resource limits.
    Active,
    /// A limit was exceeded and rollback is pending at the next frame boundary.
    Quarantined,
    /// The caller successfully rolled back the Mod.
    RolledBack,
}

/// Diagnostic emitted after a frame-boundary Mod rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModRuntimeDiagnostic {
    /// Stable diagnostic code (`W603`).
    pub code: &'static str,
    /// First usage sample which exceeded a limit.
    pub usage: ModRuntimeUsage,
    /// Limits in force when the Mod exceeded its budget.
    pub limits: ModRuntimeUsage,
}

/// Blur radius and ceiling at the first frame quota breach.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModBlurBreach {
    /// Reported live radius, in logical density-independent pixels.
    pub radius_dp: f32,
    /// Effective mount ceiling, capped at 64 dp.
    pub limit_dp: f32,
}

/// Records quota breaches during layout and settles rollback only during frame preparation.
#[derive(Debug)]
pub struct ModRuntimeLedger {
    limits: ModRuntimeUsage,
    state: ModRuntimeState,
    overflow: ModRuntimeUsage,
    blur_breach: Option<ModBlurBreach>,
}

impl ModRuntimeLedger {
    /// Creates an active ledger for an admitted Mod using its mount's limits.
    pub fn new(limits: ModRuntimeUsage) -> Self {
        Self {
            limits,
            state: ModRuntimeState::Active,
            overflow: ModRuntimeUsage::default(),
            blur_breach: None,
        }
    }

    /// Returns the current quarantine state.
    pub const fn state(&self) -> ModRuntimeState {
        self.state
    }

    /// Records a live usage sample. The first breach latches quarantine with no tree mutation.
    pub fn record_usage(&mut self, usage: ModRuntimeUsage) -> ModRuntimeState {
        self.record(usage, None)
    }

    /// Also checks the maximum live Mod blur radius against the mount and ABI ceilings.
    pub fn record_usage_with_blur(
        &mut self,
        usage: ModRuntimeUsage,
        radius_dp: f32,
        limit_dp: f32,
    ) -> ModRuntimeState {
        let limit_dp = finite_non_negative(limit_dp).min(64.0);
        let blur = (!(0.0..=limit_dp).contains(&radius_dp)).then_some(ModBlurBreach {
            radius_dp,
            limit_dp,
        });
        self.record(usage, blur)
    }

    fn record(&mut self, usage: ModRuntimeUsage, blur: Option<ModBlurBreach>) -> ModRuntimeState {
        if self.state == ModRuntimeState::Active
            && (blur.is_some() || !usage.fits_within(self.limits))
        {
            self.overflow = usage;
            self.blur_breach = blur;
            self.state = ModRuntimeState::Quarantined;
        }
        self.state
    }

    /// Returns blur details when the sample that latched quarantine breached this ceiling.
    pub const fn blur_breach(&self) -> Option<ModBlurBreach> {
        self.blur_breach
    }

    pub(crate) fn mark_rolled_back(&mut self) {
        self.state = ModRuntimeState::RolledBack;
    }

    /// At frame preparation, performs the caller's atomic rollback and emits its diagnostic once.
    /// A rollback failure leaves the Mod quarantined so preparation can retry.
    pub fn prepare_frame<E>(
        &mut self,
        rollback: impl FnOnce() -> Result<(), E>,
    ) -> Result<Option<ModRuntimeDiagnostic>, E> {
        if self.state != ModRuntimeState::Quarantined {
            return Ok(None);
        }
        rollback()?;
        self.state = ModRuntimeState::RolledBack;
        Ok(Some(ModRuntimeDiagnostic {
            code: "W603",
            usage: self.overflow,
            limits: self.limits,
        }))
    }
}
