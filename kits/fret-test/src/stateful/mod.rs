//! One bounded operation stream for deterministic properties, corpus replay, and libFuzzer.

mod collections;
mod controls;
mod fixture;
mod number;
mod ops;
mod overlay;
mod palette;
mod runner;
mod tree_drag;
mod virtual_a11y;

use crate::FretTester;
use fixture::{key, node};

pub use ops::{UiOp, decode_ops};
pub use runner::run_ops;

/// Transitions that actually occurred and passed their oracle checks during a replay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Observations {
    pub checked_frames: usize,
    pub preserved_list_anchors: usize,
    pub offscreen_list_pin: bool,
    pub pending_offscreen_focus: usize,
    pub cancelled_offscreen_focus: usize,
    pub revealed_offscreen_focus: usize,
    pub ime_preedit: bool,
    pub ime_row_reuse: bool,
    pub ime_cancelled: bool,
    pub ime_committed: bool,
    pub awaiting_receipt: bool,
    pub immediate_receipts: usize,
    pub delayed_receipts: usize,
    pub rejected_receipts: usize,
    pub stale_receipt_during_edit: bool,
    pub rejected_patches: usize,
    pub rejected_patch_with_preedit: bool,
    pub overlay_anchor_retirements: usize,
    pub overlay_anchor_width_resizes: usize,
    pub clipped_anchors: usize,
    pub detached_anchors: usize,
    pub removal_storm: bool,
    pub gesture_storms: usize,
    pub gesture_winners: usize,
    pub edit_begins: usize,
    pub edit_commits: usize,
    pub edit_cancels: usize,
    pub retired_edit_occupants: usize,
    pub seat_storms: usize,
    pub seat_disconnects: usize,
    pub drag_reload_escapes: usize,
    pub virtual_filter_cycles: usize,
    pub preference_toggles: usize,
    pub preference_toggles_with_overlay: usize,
    pub ime_external_replaces: usize,
    pub accesskit_actions: usize,
    pub caption_updates: usize,
    pub pin_submissions: usize,
    pub tab_selections: usize,
    pub hold_completions: usize,
    pub hold_cancellations: usize,
    pub virtual_accesskit_reveals: usize,
    pub palette_pending_reveals: usize,
    pub palette_query_reranks: usize,
    pub palette_reconciled_reveals: usize,
    pub palette_blocked_enters: usize,
    pub palette_executions: usize,
    pub tree_drag_invalidations: usize,
    pub tree_drag_slot_reuses: usize,
    pub tree_drag_stale_samples: usize,
    pub tree_drag_concurrent_seats: usize,
    pub tree_drag_drops: usize,
}
