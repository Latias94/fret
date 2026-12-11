use fret_data::{SandboxLimit, ValidationKind};
use fret_fuzz::{
    MAX_FRETB_BYTES, MAX_INPUT_BYTES, a11y_actions, asset_uri, blueprint, cpu_raster, data_patch,
    decode_fretb, expression, layout_bidi, lsp_incremental, patch_batch, sample_fretb,
    sample_fretb_layer_mutations, sample_fretpak, stateful_ui,
};
use fret_loader::LoadError;

mod vertical;

#[test]
fn blueprint_corpus() {
    for seed in [
        include_bytes!("../corpus/parse_blueprint/panel.fret").as_slice(),
        include_bytes!("../corpus/parse_blueprint/trailing_operators.fret").as_slice(),
    ] {
        let parsed = blueprint(seed).unwrap().unwrap();
        assert_eq!(parsed.declarations("component").count(), 1);
    }

    let truncated = include_bytes!("../corpus/parse_blueprint/truncated.fret");
    assert!(matches!(blueprint(truncated), Some(Err(_))));

    let late_modifier = include_bytes!("../corpus/parse_blueprint/late_self_modifier.fret");
    let error = blueprint(late_modifier).unwrap().unwrap_err();
    assert!(!error.to_string().is_empty());
}

#[test]
fn expression_corpus() {
    let arithmetic = include_bytes!("../corpus/parse_expr/arithmetic.txt");
    let conditional = include_bytes!("../corpus/parse_expr/conditional.txt");
    for seed in [arithmetic.as_slice(), conditional.as_slice()] {
        let parsed = expression(seed).unwrap().unwrap();
        assert!(parsed.is_ok());
    }

    let truncated = include_bytes!("../corpus/parse_expr/truncated.txt");
    assert!(matches!(expression(truncated), Some(Err(_))));
}

#[test]
fn patch_corpus() {
    let update = include_bytes!("../corpus/patch_ops/update.json");
    patch_batch(update).unwrap().unwrap();

    let disallowed_tag = include_bytes!("../corpus/patch_ops/disallowed_tag.json");
    let issues = patch_batch(disallowed_tag).unwrap().unwrap_err();
    assert_eq!(issues[0].kind, ValidationKind::Tag, "{issues:?}");

    let batch_limit = include_bytes!("../corpus/patch_ops/batch_limit.json");
    let issues = patch_batch(batch_limit).unwrap().unwrap_err();
    assert_eq!(
        issues[0].kind,
        ValidationKind::Limit(SandboxLimit::PatchOpsPerBatch),
    );

    let unknown_op = include_bytes!("../corpus/patch_ops/unknown_op.json");
    assert!(patch_batch(unknown_op).is_none());
}

#[test]
fn asset_uri_corpus() {
    let local = include_bytes!("../corpus/asset_uri/local.txt");
    let local = asset_uri(local).unwrap().unwrap();
    assert_eq!(local.as_str(), "art/icons/ready.png");
    assert_eq!(local.package_id(), None);
    assert_eq!(local.scheme(), None);

    let package = include_bytes!("../corpus/asset_uri/package.txt");
    let package = asset_uri(package).unwrap().unwrap();
    assert_eq!(package.package_id(), Some("@sample/ui"));
    assert_eq!(package.rel_path(), "icon.png");

    let scheme = include_bytes!("../corpus/asset_uri/scheme.txt");
    let scheme = asset_uri(scheme).unwrap().unwrap();
    assert_eq!(scheme.scheme(), Some("atlas"));
    assert_eq!(scheme.scheme_path(), Some("preview/icons/ready.png"));

    let missing_path = include_bytes!("../corpus/asset_uri/missing_path.txt");
    assert!(matches!(asset_uri(missing_path), Some(Err(_))));
}

#[test]
fn input_bounds() {
    let over_limit = [b'a'; MAX_INPUT_BYTES + 1];
    for seed in [over_limit.as_slice(), &[0xff]] {
        assert!(blueprint(seed).is_none());
        assert!(expression(seed).is_none());
        assert!(patch_batch(seed).is_none());
        assert!(asset_uri(seed).is_none());
    }
}

#[test]
fn stateful_ime_rebind_replays_with_a_pending_host_write() {
    use fret_test::stateful::UiOp::*;

    let (ops, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/ime-rebind-receipt"));
    assert_eq!(
        ops,
        [
            TypeNumber(70),
            SubmitNumber,
            RenameRow(0),
            ImePreedit,
            TreeScroll(32),
            OpenLayer {
                hide_when_detached: true,
                autofocus: false
            },
            DeleteAnchor,
            Patch {
                width: 78,
                reject: true
            },
            LayoutStyle(78),
            WriteNumber(19),
            Frame,
            AckNumber(42),
            EchoNumber,
            ImeCommit,
        ]
    );
    assert!(observed.awaiting_receipt, "{observed:?}");
    assert_eq!(observed.delayed_receipts, 1);
    assert!(
        observed.ime_preedit && observed.ime_row_reuse && observed.ime_committed,
        "{observed:?}"
    );
    assert_eq!(observed.overlay_anchor_retirements, 1);
    assert_eq!(observed.rejected_patches, 1);
    assert!(observed.rejected_patch_with_preedit, "{observed:?}");
}

#[test]
fn virtual_rows_preserve_anchors_pins_and_focus_requests() {
    let (_, observed) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/virtual-anchors-and-cancel"
    ));
    assert_eq!(observed.preserved_list_anchors, 3);
    assert!(observed.offscreen_list_pin, "{observed:?}");
    assert_eq!(observed.pending_offscreen_focus, 2);
    assert_eq!(observed.cancelled_offscreen_focus, 1);
    assert_eq!(observed.revealed_offscreen_focus, 1);

    let (_, observed) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/virtual-cancel-default"
    ));
    assert_eq!(observed.pending_offscreen_focus, 1);
    assert_eq!(observed.cancelled_offscreen_focus, 1);
}

#[test]
fn ime_cancellation_clears_a_live_preedit() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/ime-cancel"));
    assert!(
        observed.ime_preedit && observed.ime_cancelled,
        "{observed:?}"
    );
}

#[test]
fn controlled_receipts_settle_pending_numeric_edits() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/controlled-receipts"));
    assert!(observed.awaiting_receipt, "{observed:?}");
    assert_eq!(observed.immediate_receipts, 1);
    assert_eq!(observed.delayed_receipts, 1);
    assert_eq!(observed.rejected_receipts, 2);
    assert!(observed.stale_receipt_during_edit, "{observed:?}");
    assert_eq!(observed.rejected_patches, 1);
}

#[test]
fn overlay_anchor_policies_survive_retirement_and_removal_storms() {
    let (_, observed) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/overlay-policies-and-churn"
    ));
    assert_eq!(observed.clipped_anchors, 2);
    assert_eq!(observed.detached_anchors, 2);
    assert_eq!(observed.overlay_anchor_retirements, 2);
    assert!(observed.removal_storm, "{observed:?}");
}

#[test]
fn anchor_matched_overlay_reflows_with_its_anchor() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/overlay-anchor-width"));
    assert_eq!(observed.overlay_anchor_width_resizes, 2);
}

#[test]
fn gesture_storms_settle_each_edit_once_and_retire_stale_leases() {
    use fret_test::stateful::UiOp::GestureStorm;

    let (ops, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/gesture-storms"));
    assert_eq!(
        ops,
        [
            GestureStorm(0),
            GestureStorm(1),
            GestureStorm(2),
            GestureStorm(3)
        ]
    );
    assert_eq!(observed.gesture_storms, 4);
    assert_eq!(observed.gesture_winners, 4);
    assert_eq!(observed.edit_begins, 4);
    assert_eq!(observed.edit_commits, 2);
    assert_eq!(observed.edit_cancels, 2);
    assert_eq!(observed.retired_edit_occupants, 2);
}

#[test]
fn seat_storms_preserve_four_seat_isolation_and_disconnects() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/seat-storms"));
    assert_eq!(observed.seat_storms, 6, "{observed:?}");
    assert!(observed.seat_disconnects >= 4, "{observed:?}");
}

#[test]
fn mid_drag_reload_and_escape_cancel_cleanly_roll_back_leases() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/drag-reload-escape"));
    assert_eq!(observed.drag_reload_escapes, 4, "{observed:?}");
    assert_eq!(observed.edit_begins, 4, "{observed:?}");
    assert_eq!(observed.edit_commits, 0, "{observed:?}");
    assert_eq!(observed.edit_cancels, 4, "{observed:?}");
}

#[test]
fn virtual_filter_cycles_preserve_scroll_anchor_and_pins() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/virtual-filter-cycle"));
    assert_eq!(observed.virtual_filter_cycles, 3, "{observed:?}");
    assert!(observed.offscreen_list_pin, "{observed:?}");
}

#[test]
fn live_preference_toggles_preserve_open_overlay_invariants() {
    let (_, observed) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/preferences-mid-overlay"
    ));
    assert_eq!(observed.preference_toggles, 4, "{observed:?}");
    assert_eq!(observed.preference_toggles_with_overlay, 4, "{observed:?}");
    assert_eq!(observed.overlay_anchor_retirements, 1, "{observed:?}");
}

#[test]
fn ime_preedit_survives_external_replacement_and_recovers_on_cancel() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/ime-external-replace"));
    assert_eq!(observed.ime_external_replaces, 2, "{observed:?}");
    assert_eq!(observed.immediate_receipts, 1, "{observed:?}");
}

#[test]
fn accesskit_roundtrips_drive_focus_and_numeric_settlement() {
    assert_eq!(stateful_ui(&[43, 0]).1.accesskit_actions, 1, "prefix 1");
    assert_eq!(
        stateful_ui(&[43, 0, 43, 2]).1.accesskit_actions,
        2,
        "prefix 2"
    );
    assert_eq!(
        stateful_ui(&[43, 0, 43, 2, 43, 3]).1.accesskit_actions,
        3,
        "prefix 3"
    );
    assert_eq!(
        stateful_ui(&[43, 0, 43, 2, 43, 3, 43, 4])
            .1
            .accesskit_actions,
        4,
        "prefix 4"
    );
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/accesskit-roundtrip"));
    assert_eq!(observed.accesskit_actions, 5, "{observed:?}");
}

#[test]
fn caption_and_authored_controls_reach_their_committed_states() {
    use fret_test::stateful::UiOp::*;

    let (ops, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/authored-controls"));
    assert_eq!(
        ops,
        [
            WriteCaption(2),
            PinInput(0),
            Tabs(0),
            HoldButton(0),
            HoldButton(3)
        ]
    );
    assert_eq!(observed.caption_updates, 1);
    assert_eq!(observed.pin_submissions, 1);
    assert_eq!(observed.tab_selections, 1);
    assert_eq!(observed.hold_completions, 1);
    assert_eq!(observed.hold_cancellations, 1);
}

#[test]
fn virtual_accesskit_seed_checks_deadlines_and_reveals_a_live_row() {
    let (ops, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/virtual-accesskit"));
    assert_eq!(ops, [fret_test::stateful::UiOp::VirtualAccessKit(0)]);
    assert_eq!(observed.virtual_accesskit_reveals, 1);
}

#[test]
fn virtual_palette_executes_the_live_result_after_query_readback() {
    let (_, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/palette-readback"));
    assert_eq!(observed.palette_pending_reveals, 3, "{observed:?}");
    assert_eq!(observed.palette_blocked_enters, 1, "{observed:?}");
    assert_eq!(observed.palette_query_reranks, 1, "{observed:?}");
    assert_eq!(observed.palette_reconciled_reveals, 1, "{observed:?}");
    assert_eq!(observed.palette_executions, 1, "{observed:?}");
}

#[test]
fn palette_interleaving_probe() {
    use fret_test::stateful::{UiOp, run_ops};

    let mut state = 729_143_u64;
    for _ in 0..64 {
        let mut ops = vec![UiOp::Palette(0)];
        ops.extend((0..40).map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            UiOp::Palette((state >> 32) as u8)
        }));
        if let Err(error) = std::panic::catch_unwind(|| run_ops(&ops)) {
            eprintln!("{ops:?}");
            std::panic::resume_unwind(error);
        }
    }
}

#[test]
fn pooled_tree_drag_retires_the_source_before_stale_pointer_delivery() {
    use fret_test::stateful::UiOp::TreeRowDrag;

    let (ops, observed) = stateful_ui(include_bytes!("../corpus/stateful_ui/pooled-tree-drag"));
    assert_eq!(
        ops,
        [
            TreeRowDrag(0),
            TreeRowDrag(1),
            TreeRowDrag(7),
            TreeRowDrag(13),
            TreeRowDrag(19)
        ]
    );
    assert_eq!(observed.tree_drag_drops, 1, "{observed:?}");
    assert_eq!(observed.tree_drag_concurrent_seats, 5, "{observed:?}");
    assert_eq!(observed.tree_drag_invalidations, 4, "{observed:?}");
    assert_eq!(observed.tree_drag_slot_reuses, 2, "{observed:?}");
    assert_eq!(observed.tree_drag_stale_samples, 12, "{observed:?}");
}

#[test]
fn t1_stateful_expansion_seeds_replay_cleanly() {
    let (_, menu) = stateful_ui(include_bytes!("../corpus/stateful_ui/menu-corridor-chaos"));
    assert_eq!(menu.menu_hover_switches, 1);
    assert_eq!(menu.menu_corridor_wheels, 1);
    assert_eq!(menu.menu_context_reopens, 1);
    assert_eq!(menu.menu_reloads, 1);

    let (_, hover_toast) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/hover-toast-lifecycle"
    ));
    assert_eq!(hover_toast.hover_seat_retirements, 1);
    assert_eq!(hover_toast.hover_warm_reopens, 1);
    assert_eq!(hover_toast.toast_timer_resumes, 1);
    assert_eq!(hover_toast.toast_swipe_dismissals, 1);
    assert_eq!(hover_toast.toast_slot_reuses, 1);

    let (_, gesture) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/nested-drawer-carousel-gestures"
    ));
    assert_eq!(gesture.gesture_nest_carousel_wins, 6);
    assert_eq!(gesture.gesture_nest_drawer_wins, 4);
    assert_eq!(gesture.gesture_nest_scroll_wins, 2);
    assert_eq!(gesture.gesture_nest_cancels, 4);

    let (_, form_range) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/form-submit-and-range-bounds"
    ));
    assert_eq!(form_range.form_validation_receipts, 8);
    assert_eq!(form_range.form_submit_acks, 1);
    assert_eq!(form_range.form_submit_rejections, 1);
    assert_eq!(form_range.form_submit_retirements, 2);
    assert_eq!(form_range.range_commits, 12);
    assert_eq!(form_range.range_cancels, 4);

    let (_, game) = stateful_ui(include_bytes!(
        "../corpus/stateful_ui/game-seat-slot-radial-capture"
    ));
    assert_eq!(game.game_seat_retirements, 8);
    assert_eq!(game.game_slot_transfers, 4);
    assert_eq!(game.game_radial_selections, 4);
    assert_eq!(game.game_capture_bindings, 4);
}

#[test]
fn vertical_kit_corpus() {
    for seed in [
        b"\x00\x08",
        b"\x01\xff",
        b"\x02\x01",
        b"\x03\x01",
        b"\x04\x04",
        b"\x05\x02",
        b"\x06\x01",
    ] {
        vertical::replay(seed);
    }
}

#[test]
fn vertical_kit_prng_sweep_covers_all_seven_kits() {
    let mut state = 0x7e27_1ca1_5eed_4242u64;
    for kit in 0..7u8 {
        let rounds = if kit <= 2 { 4 } else { 16 };
        for _ in 0..rounds {
            let mut buf = Vec::with_capacity(96);
            for _ in 0..96 {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                buf.push((state >> 56) as u8);
            }
            vertical::replay_stream(kit, &buf);
        }
    }
}

#[test]
fn decode_fretb_corpus_and_mutations() {
    // Valid ABI v1 .fretb and .fretpak containers must verify cleanly.
    let bundle = sample_fretb();
    let pak = sample_fretpak();
    assert!(decode_fretb(bundle).unwrap().is_ok());
    assert!(decode_fretb(pak).unwrap().is_ok());

    // Over-limit inputs are bounded without panicking.
    let oversized = vec![0x46u8; MAX_FRETB_BYTES + 1];
    assert!(decode_fretb(&oversized).is_none());

    // Seed files (bad magic, truncated header, tampered payload) must cleanly reject.
    for seed in [
        include_bytes!("../corpus/decode_fretb/bad_magic.bin").as_slice(),
        include_bytes!("../corpus/decode_fretb/truncated_header.bin").as_slice(),
        include_bytes!("../corpus/decode_fretb/tampered_json.bin").as_slice(),
    ] {
        assert!(matches!(decode_fretb(seed), Some(Err(_))));
    }

    // Structured layer-by-layer ABI v1 .fretb & .fretpak mutations with repaired BLAKE3_128
    // digests verify that each internal verifier stage is reached and cleanly rejected.
    for (name, bytes) in sample_fretb_layer_mutations() {
        let err = decode_fretb(&bytes)
            .expect("structured mutation fits within MAX_FRETB_BYTES")
            .expect_err("structured mutation must be rejected");
        match name {
            "bad_magic" | "bad_digest" | "bad_header_padding" | "bad_section_dir"
            | "bad_fretpak_digest" => {
                assert_eq!(err, LoadError::InvalidHeaderOrDigest, "{name}: {err:?}");
            }
            "bad_binding_hash" => {
                assert_eq!(err, LoadError::BindingOrVersionMismatch, "{name}: {err:?}");
            }
            _ => {
                let _ = err;
            }
        }
    }

    // Systematic truncation and bit-flip sweep across real ABI v1 .fretb and .fretpak containers.
    for container in [bundle, pak] {
        for cut in [
            0usize,
            1,
            4,
            8,
            16,
            32,
            48,
            container.len() / 2,
            container.len().saturating_sub(1),
        ] {
            assert!(matches!(decode_fretb(&container[..cut]), Some(Err(_))));
        }
        let step = (container.len() / 32).max(1);
        for idx in (0..container.len()).step_by(step) {
            let mut flipped = container.to_vec();
            flipped[idx] ^= 0x55;
            assert!(
                matches!(decode_fretb(&flipped), Some(Err(_))),
                "bit-flipped ABI v1 container at byte {idx} must be rejected",
            );
        }
    }
}

#[test]
fn layout_bidi_corpus_and_prng_sweep() {
    let over_limit = vec![0x2au8; MAX_INPUT_BYTES + 1];
    assert!(layout_bidi(&over_limit).is_none());
    assert!(layout_bidi(&[]).is_none());

    for seed in [
        include_bytes!("../corpus/layout_bidi/extreme_nan_inf.bin").as_slice(),
        include_bytes!("../corpus/layout_bidi/rtl_bidi_ime.bin").as_slice(),
        include_bytes!("../corpus/layout_bidi/deep_nested_scroll.bin").as_slice(),
    ] {
        let report = layout_bidi(seed).expect("seed must produce a layout report");
        assert!(report.nodes >= 4);
        assert!(report.layout_passes >= 2);
    }

    let ime_report = layout_bidi(include_bytes!("../corpus/layout_bidi/rtl_bidi_ime.bin"))
        .expect("rtl_bidi_ime seed must produce a layout report");
    assert!(
        ime_report.editors >= 1,
        "rtl_bidi_ime seed must mount at least one text editor: {ime_report:?}",
    );
    assert!(
        ime_report.ime_preedits >= 1 && ime_report.ime_commits >= 1,
        "rtl_bidi_ime seed must execute real IME preedit and commit transitions: {ime_report:?}",
    );

    // 48 deterministic pseudo-random torture streams covering NaN/Inf/RTL/IME/ZWJ.
    let mut state = 0x5eed_cafe_1234_5678u64;
    for _ in 0..48 {
        let mut buf = Vec::with_capacity(96);
        for _ in 0..96 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            buf.push((state >> 56) as u8);
        }
        let report = layout_bidi(&buf).expect("prng buffer must run cleanly");
        assert!(report.layout_passes >= 2);
    }
}

#[test]
fn cpu_raster_corpus_and_recovery_sweep() {
    let over_limit = vec![0x11u8; MAX_INPUT_BYTES + 1];
    assert!(cpu_raster(&over_limit).is_none());
    assert!(cpu_raster(&[]).is_none());

    let balanced = cpu_raster(include_bytes!("../corpus/cpu_raster/balanced_layers.bin"))
        .expect("balanced seed runs");
    assert!(balanced.accepted, "{balanced:?}");
    assert!(balanced.recovery_pixels >= 12 * 12);

    let unbalanced = cpu_raster(include_bytes!(
        "../corpus/cpu_raster/unbalanced_recovery.bin"
    ))
    .expect("unbalanced seed runs");
    assert!(unbalanced.invalid_draw_list, "{unbalanced:?}");
    assert!(unbalanced.recovery_pixels >= 12 * 12);

    let extreme = cpu_raster(include_bytes!("../corpus/cpu_raster/extreme_nan_blur.bin"))
        .expect("extreme seed runs");
    assert!(extreme.recovery_pixels >= 12 * 12);

    let mut state = 0xcafe_babe_9876_5432u64;
    for _ in 0..64 {
        let mut buf = Vec::with_capacity(80);
        for _ in 0..80 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            buf.push((state >> 56) as u8);
        }
        let report = cpu_raster(&buf).expect("prng cpu_raster buffer runs");
        assert!(report.recovery_pixels >= 12 * 12);
    }
}

#[test]
fn a11y_actions_corpus_and_prng_sweep() {
    let over_limit = vec![0x22u8; MAX_INPUT_BYTES + 1];
    assert!(a11y_actions(&over_limit).is_none());
    assert!(a11y_actions(&[]).is_none());

    let modal = a11y_actions(include_bytes!("../corpus/a11y_actions/modal_occlusion.bin"))
        .expect("modal_occlusion seed runs");
    assert!(modal.modal_toggles >= 2, "{modal:?}");
    assert!(modal.actions >= 4, "{modal:?}");

    let rels = a11y_actions(include_bytes!(
        "../corpus/a11y_actions/relations_virtual_actions.bin"
    ))
    .expect("relations seed runs");
    assert!(rels.updates >= 2 && rels.actions >= 3, "{rels:?}");

    let stale = a11y_actions(include_bytes!(
        "../corpus/a11y_actions/stale_removed_targets.bin"
    ))
    .expect("stale seed runs");
    assert!(stale.actions >= 4, "{stale:?}");

    let mut state = 0xa117_0001_55aa_ff00u64;
    for _ in 0..48 {
        let mut buf = Vec::with_capacity(64);
        for _ in 0..64 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            buf.push((state >> 56) as u8);
        }
        let report = a11y_actions(&buf).expect("prng a11y buffer runs");
        assert!(report.updates >= 1);
    }
}

#[test]
fn data_patch_corpus_and_rollback_sweep() {
    let over_limit = vec![0x33u8; MAX_INPUT_BYTES + 1];
    assert!(data_patch(&over_limit).is_none());
    assert!(data_patch(&[]).is_none());

    let rollback = data_patch(include_bytes!("../corpus/data_patch/reactive_rollback.bin"))
        .expect("reactive_rollback seed runs");
    assert!(rollback.patches_accepted >= 1, "{rollback:?}");
    assert!(rollback.patches_rolled_back >= 2, "{rollback:?}");

    let schema = data_patch(include_bytes!(
        "../corpus/data_patch/list_record_schema.bin"
    ))
    .expect("list_record_schema seed runs");
    assert!(schema.rejected_writes >= 4, "{schema:?}");

    let ingress = data_patch(include_bytes!(
        "../corpus/data_patch/ingress_and_faults.bin"
    ))
    .expect("ingress_and_faults seed runs");
    assert!(ingress.ingress_drains >= 2, "{ingress:?}");

    let mut state = 0xda7a_7a7c_0123_4567u64;
    for _ in 0..48 {
        let mut buf = Vec::with_capacity(64);
        for _ in 0..64 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            buf.push((state >> 56) as u8);
        }
        let report = data_patch(&buf).expect("prng data_patch buffer runs");
        assert!(
            report.writes
                + report.patches_accepted
                + report.patches_rolled_back
                + report.ingress_drains
                >= 1
        );
    }
}

#[test]
fn lsp_incremental_corpus_and_utf16_sweep() {
    let over_limit = vec![0x44u8; MAX_INPUT_BYTES + 1];
    assert!(lsp_incremental(&over_limit).is_none());
    assert!(lsp_incremental(&[]).is_none());

    for seed in [
        include_bytes!("../corpus/lsp_incremental/utf16_surrogates_crlf.bin").as_slice(),
        include_bytes!("../corpus/lsp_incremental/syntax_recovery_churn.bin").as_slice(),
        include_bytes!("../corpus/lsp_incremental/tokens_and_selectors.bin").as_slice(),
    ] {
        let report = lsp_incremental(seed).expect("lsp_incremental seed runs");
        assert!(report.edits_applied >= 3, "{report:?}");
        assert!(report.tooling_probes >= 1, "{report:?}");
    }

    let mut state = 0x15a7_f00d_dead_beefu64;
    for _ in 0..48 {
        let mut buf = Vec::with_capacity(64);
        for _ in 0..64 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            buf.push((state >> 56) as u8);
        }
        let report = lsp_incremental(&buf).expect("prng lsp_incremental buffer runs");
        assert!(report.edits_applied >= 1);
    }
}
