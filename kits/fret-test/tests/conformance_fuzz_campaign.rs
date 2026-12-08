//! High-iteration deterministic stateful oracle fuzzing campaign.
//!
//! Blasts 1,024 pseudo-random 64-byte `UiOp` programs (sharded across 32 parallel tests for
//! multicore CI speed) through the full stateful surface oracle (live AccessKit consumer tree,
//! clean-cache Taffy layout equivalence, edit lease / transaction lifecycle, virtual row/tree
//! anchors, multi-seat storms, IME preedit/replacement, overlays, and hot reload), shrinking any
//! discovered counterexample via `ddmin`.

#![cfg(feature = "stateful")]

use fret_test::{
    ddmin,
    stateful::{UiOp, decode_ops, run_ops},
};

fn splitmix64_bytes<const N: usize>(state: &mut u64) -> [u8; N] {
    std::array::from_fn(|_| {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut word = *state;
        word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (word ^ (word >> 31)) as u8
    })
}

fn run_catching(ops: &[UiOp]) -> Result<(), String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = run_ops(ops);
    }))
    .map_err(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_else(|| "non-string panic payload".to_owned())
    })
}

fn run_shard(shard: usize) {
    const SHARD_SIZE: usize = 32;
    let start = shard * SHARD_SIZE;
    let stride = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(64 * SHARD_SIZE as u64);
    let mut rng = 0x517c_c1b7_2722_0a95u64.wrapping_add((shard as u64).wrapping_mul(stride));
    for offset in 0..SHARD_SIZE {
        let seed = start + offset;
        let bytes = splitmix64_bytes::<64>(&mut rng);
        let ops = decode_ops(&bytes);
        if let Err(error) = run_catching(&ops) {
            let minimal = ddmin(&ops, |candidate| run_catching(candidate).is_err())
                .unwrap_or_else(|| ops.clone());
            panic!(
                "stateful fuzz seed {seed} failed!\nerror: {error}\nminimized ({} -> {} ops): {minimal:#?}\noriginal bytes: {bytes:?}",
                ops.len(),
                minimal.len(),
            );
        }
    }
}

/// Pinned ddmin regression from Seed 9 (38 -> 3 ops): programmatic `focus_tree_item` blurring an
/// unsubmitted `DragNumber` text draft must retire the draft on the same frame instead of leaving
/// a zombie draft that silently cancels on a later unrelated `store.set`.
#[test]
fn pinned_seed_9_tree_focus_retires_blurred_number_draft_before_host_write() {
    let _ = run_ops(&[
        UiOp::TypeNumber(30),
        UiOp::TreeFocus {
            at: 253,
            cancel: false,
        },
        UiOp::WriteNumber(143),
    ]);
}

/// Pinned ddmin regression from Seed 45 (35 -> 2 ops): AccessKit `Action::Focus` moving focus
/// off a `DragNumber` editor must cleanly retire its unsubmitted text draft on the same frame.
#[test]
fn pinned_seed_45_accesskit_focus_retires_blurred_number_draft() {
    let _ = run_ops(&[UiOp::TypeNumber(207), UiOp::AccessKitAction(155)]);
}

/// Pinned ddmin regression from Seed 80 (36 -> 5 ops): blurring a `DragNumber` draft that had a
/// `WriteIssue::Conflict` must clear the conflict alongside the cancelled draft rather than
/// stranding a stale `Conflict(old)` issue after subsequent external host writes.
#[test]
fn pinned_seed_80_blurred_conflict_clears_before_subsequent_external_write() {
    let _ = run_ops(&[
        UiOp::TypeNumber(125),
        UiOp::WriteNumber(90),
        UiOp::RenameRow(172),
        UiOp::ImeCommit,
        UiOp::ImeExternalReplace(98),
    ]);
}

/// Pinned ddmin regression from Seed 154 (33 -> 3 ops): host rejection arriving after a pointer
/// blur-commit retires the reopened draft via `end_blurred_number_edit` while preserving `Rejected`.
#[test]
fn pinned_seed_154_blurred_commit_rejection_retires_reopened_draft_and_keeps_issue() {
    let _ = run_ops(&[
        UiOp::TypeNumber(161),
        UiOp::Pointer(180),
        UiOp::RejectNumber { keep_draft: false },
    ]);
}

/// Pinned ddmin regression from Seed 257 (33 -> 4 ops): multi-seat storms while a numeric draft
/// is active and an overlay anchor detaches must keep the primary draft consistent.
#[test]
fn pinned_seed_257_seat_storm_with_detached_anchor_and_active_number_draft() {
    let _ = run_ops(&[
        UiOp::TypeNumber(105),
        UiOp::OpenLayer {
            hide_when_detached: false,
            autofocus: false,
        },
        UiOp::DetachAnchor,
        UiOp::SeatStorm(152),
    ]);
}

/// Pinned ddmin regression from Seed 270 (33 -> 5 ops): deleting the active virtual TreeView row
/// after inline rename commits must repair active-descendant focus cleanly to the nearest surviving
/// neighbor row instead of leaving a stale handle or jumping to an unmounted row 0.
#[test]
fn pinned_seed_270_deleting_active_tree_row_after_rename_repairs_active_descendant() {
    let _ = run_ops(&[
        UiOp::RenameRow(185),
        UiOp::ImeCommit,
        UiOp::TreeChange {
            at: 212,
            insert: true,
        },
        UiOp::TreeChange {
            at: 69,
            insert: false,
        },
        UiOp::TreeChange {
            at: 41,
            insert: false,
        },
    ]);
}

/// Pinned ddmin regression from Seed 825 (33 -> 4 ops): typing a new number after a blurred
/// commit rejection clears the stale `WriteIssue::Rejected` while opening a fresh draft.
#[test]
fn pinned_seed_825_typing_new_number_after_blurred_rejection_clears_issue() {
    let _ = run_ops(&[
        UiOp::TypeNumber(35),
        UiOp::Pointer(132),
        UiOp::RejectNumber { keep_draft: false },
        UiOp::TypeNumber(203),
    ]);
}

#[test]
fn stateful_fuzz_shard_0() {
    run_shard(0);
}
#[test]
fn stateful_fuzz_shard_1() {
    run_shard(1);
}
#[test]
fn stateful_fuzz_shard_2() {
    run_shard(2);
}
#[test]
fn stateful_fuzz_shard_3() {
    run_shard(3);
}
#[test]
fn stateful_fuzz_shard_4() {
    run_shard(4);
}
#[test]
fn stateful_fuzz_shard_5() {
    run_shard(5);
}
#[test]
fn stateful_fuzz_shard_6() {
    run_shard(6);
}
#[test]
fn stateful_fuzz_shard_7() {
    run_shard(7);
}
#[test]
fn stateful_fuzz_shard_8() {
    run_shard(8);
}
#[test]
fn stateful_fuzz_shard_9() {
    run_shard(9);
}
#[test]
fn stateful_fuzz_shard_10() {
    run_shard(10);
}
#[test]
fn stateful_fuzz_shard_11() {
    run_shard(11);
}
#[test]
fn stateful_fuzz_shard_12() {
    run_shard(12);
}
#[test]
fn stateful_fuzz_shard_13() {
    run_shard(13);
}
#[test]
fn stateful_fuzz_shard_14() {
    run_shard(14);
}
#[test]
fn stateful_fuzz_shard_15() {
    run_shard(15);
}
#[test]
fn stateful_fuzz_shard_16() {
    run_shard(16);
}
#[test]
fn stateful_fuzz_shard_17() {
    run_shard(17);
}
#[test]
fn stateful_fuzz_shard_18() {
    run_shard(18);
}
#[test]
fn stateful_fuzz_shard_19() {
    run_shard(19);
}
#[test]
fn stateful_fuzz_shard_20() {
    run_shard(20);
}
#[test]
fn stateful_fuzz_shard_21() {
    run_shard(21);
}
#[test]
fn stateful_fuzz_shard_22() {
    run_shard(22);
}
#[test]
fn stateful_fuzz_shard_23() {
    run_shard(23);
}
#[test]
fn stateful_fuzz_shard_24() {
    run_shard(24);
}
#[test]
fn stateful_fuzz_shard_25() {
    run_shard(25);
}
#[test]
fn stateful_fuzz_shard_26() {
    run_shard(26);
}
#[test]
fn stateful_fuzz_shard_27() {
    run_shard(27);
}
#[test]
fn stateful_fuzz_shard_28() {
    run_shard(28);
}
#[test]
fn stateful_fuzz_shard_29() {
    run_shard(29);
}
#[test]
fn stateful_fuzz_shard_30() {
    run_shard(30);
}
#[test]
fn stateful_fuzz_shard_31() {
    run_shard(31);
}
