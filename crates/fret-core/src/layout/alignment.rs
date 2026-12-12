//! Authored layout keywords, translated to solver keywords at projection time.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

macro_rules! solver_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[repr(u8)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
        pub enum $name { $($(#[$variant_meta])* $variant),+ }

        impl $name {
            pub(super) const fn to_taffy(self) -> taffy::$name {
                match self { $(Self::$variant => taffy::$name::$variant),+ }
            }
        }
    };
}

solver_enum! {
    /// Main axis and ordering of legacy flex items.
    FlexDirection {
        /// Items progress along the inline axis.
        #[default] Row,
        /// Items progress along the block axis.
        Column,
        /// Items progress in reverse inline order.
        RowReverse,
        /// Items progress in reverse block order.
        ColumnReverse,
    }
}

impl FlexDirection {
    /// Whether the flex main axis is horizontal.
    pub const fn is_row(self) -> bool {
        matches!(self, Self::Row | Self::RowReverse)
    }

    /// Whether the flex main axis is vertical.
    pub const fn is_column(self) -> bool {
        !self.is_row()
    }

    /// Whether the flex progression is reversed.
    pub const fn is_reverse(self) -> bool {
        matches!(self, Self::RowReverse | Self::ColumnReverse)
    }
}

/// Flex line wrapping policy.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FlexWrap {
    /// Place all items on one line.
    NoWrap,
    /// Wrap in cross-axis order.
    Wrap,
    /// Wrap in reversed cross-axis order.
    WrapReverse,
    /// Use the topology's default wrapping behavior.
    #[default]
    Auto,
}

impl FlexWrap {
    pub(super) const fn to_taffy(self, flow: bool) -> taffy::FlexWrap {
        match self {
            Self::Auto if flow => taffy::FlexWrap::Wrap,
            Self::Auto | Self::NoWrap => taffy::FlexWrap::NoWrap,
            Self::Wrap => taffy::FlexWrap::Wrap,
            Self::WrapReverse => taffy::FlexWrap::WrapReverse,
        }
    }
}

solver_enum! {
    /// Automatic grid traversal and packing.
    GridAutoFlow {
        /// Fill a row before advancing to the next row.
        #[default] Row,
        /// Fill a column before advancing to the next column.
        Column,
        /// Fill rows and backfill holes.
        RowDense,
        /// Fill columns and backfill holes.
        ColumnDense,
    }
}

macro_rules! alignment {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[repr(u8)]
        #[expect(non_camel_case_types, reason = "The public variants retain their existing names")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
        pub enum $name { $($(#[$variant_meta])* $variant),+ }

        impl $name {
            pub(super) const fn to_taffy(self) -> taffy::$name {
                match self { $(Self::$variant => taffy::$name::$variant),+ }
            }
        }
    };
}

alignment! {
    /// Alignment of an item inside its containing axis.
    AlignItems {
        /// Use the layout mode's default alignment.
        #[default] NORMAL,
        /// Align at the logical start.
        START,
        /// Align at the logical end.
        END,
        /// Align at the flex-relative start.
        FLEX_START,
        /// Align at the flex-relative end.
        FLEX_END,
        /// Align at the item's logical start.
        SELF_START,
        /// Align at the item's logical end.
        SELF_END,
        /// Center the item.
        CENTER,
        /// Align text baselines.
        BASELINE,
        /// Fill the axis when size is automatic.
        STRETCH,
        /// Align at start with safe overflow.
        SAFE_START,
        /// Align at end, falling back to start on overflow.
        SAFE_END,
        /// Align at flex start, falling back to start on overflow.
        SAFE_FLEX_START,
        /// Align at flex end, falling back to start on overflow.
        SAFE_FLEX_END,
        /// Center, falling back to start on overflow.
        SAFE_CENTER,
        /// Align at the item's start, falling back to start on overflow.
        SAFE_SELF_START,
        /// Align at the item's end, falling back to start on overflow.
        SAFE_SELF_END,
    }
}

alignment! {
    /// Distribution of content inside a container.
    AlignContent {
        /// Use the layout mode's default distribution.
        #[default] NORMAL,
        /// Pack at the logical start.
        START,
        /// Pack at the logical end.
        END,
        /// Pack at the flex-relative start.
        FLEX_START,
        /// Pack at the flex-relative end.
        FLEX_END,
        /// Pack at the center.
        CENTER,
        /// Stretch lines or tracks to use available space.
        STRETCH,
        /// Distribute space between items.
        SPACE_BETWEEN,
        /// Distribute space around items.
        SPACE_AROUND,
        /// Distribute equal space between items and at the ends.
        SPACE_EVENLY,
        /// Pack at start with safe overflow.
        SAFE_START,
        /// Pack at end, falling back to start on overflow.
        SAFE_END,
        /// Pack at flex start, falling back to start on overflow.
        SAFE_FLEX_START,
        /// Pack at flex end, falling back to start on overflow.
        SAFE_FLEX_END,
        /// Pack at the center, falling back to start on overflow.
        SAFE_CENTER,
    }
}

/// A child's cross-axis or block-axis alignment override.
pub type AlignSelf = AlignItems;
/// The default alignment along a grid's inline axis.
pub type JustifyItems = AlignItems;
/// A child's inline-axis alignment override in grid layout.
pub type JustifySelf = AlignItems;
/// The distribution along the main axis in flex or inline axis in grid.
pub type JustifyContent = AlignContent;
