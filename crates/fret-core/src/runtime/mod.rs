//! Hostless runtime storage and layout primitives.
//!
//! Pools are owned by the mount or surface that supplies their indices. Layout hooks take
//! resolved constraints so callers can apply them before consulting the solver cache.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod layout_kernel;
mod math;
mod str_scratch;
mod theme_and_text;

pub(crate) use layout_kernel::project_axis_to_taffy;
pub use layout_kernel::{
    AUTO_TRACK_SLICE, AspectRatioSizing, AxisSizing, AxisSizingColumns, CLAMPED_FIT_TRACK_SLICE,
    CellPlacement, CompactAxisSizing, ContainerTopology, DisplayMode, ExitSnapshotId,
    ExitingSnapshotQueue, FR1_TRACK_SLICE, LayoutAxis, MINMAX_ZERO_FR1_TRACK_SLICE, ModBlurBreach,
    ModRuntimeDiagnostic, ModRuntimeLedger, ModRuntimeState, ModRuntimeUsage, SplitCachePool,
    SplitScopeConfig, SplitScopeFrame, derive_aspect_ratio_known_dimensions,
    finalize_child_placement, single_cell_track,
};
pub use math::{
    CALC_POOL_INDEX_MASK, css_clamp, finite_non_negative, finite_or_zero,
    resolve_definite_border_box,
};
pub(crate) use math::{decode_calc_handle, encode_calc_handle};
pub use str_scratch::{CachedLeafText, FrameScratchBytes, STR_REF_SCRATCH_BIT, StrRef};
pub use theme_and_text::{
    ENV_TOKEN_SCHEMA, InkSlotId, LayoutNodeFlags, LexicalScopeFrame, MetricField,
    NodeTypographySlots, TextLeafPayload, TextMetrics, TextMetricsPool, TextOutline, TextShadow,
    ThemeContextId, ThemeMetricValue, ThemeScopeDiff, ThemeScopeEntry, ThemeScopeId,
    ThemeScopePool, TokenSchemaId, TokenSlotId, VIEW_TOKEN_SCHEMA,
};
