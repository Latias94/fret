use std::{any::TypeId, cell::Cell, fmt, mem::size_of, num::NonZeroU32};

use fret_core::{
    Direction, UiTree, layout,
    runtime::{
        AUTO_TRACK_SLICE, AspectRatioSizing, AxisSizing, AxisSizingColumns, CALC_POOL_INDEX_MASK,
        CLAMPED_FIT_TRACK_SLICE, CachedLeafText, CompactAxisSizing, ExitingSnapshotQueue,
        FrameScratchBytes, InkSlotId, LayoutNodeFlags, LexicalScopeFrame,
        MINMAX_ZERO_FR1_TRACK_SLICE, MetricField, ModRuntimeLedger, ModRuntimeState,
        ModRuntimeUsage, NodeTypographySlots, STR_REF_SCRATCH_BIT, SplitCachePool,
        SplitScopeConfig, SplitScopeFrame, StrRef, TextLeafPayload, TextMetrics, TextMetricsPool,
        ThemeContextId, ThemeScopeEntry, ThemeScopeId, ThemeScopePool, TokenSchemaId, TokenSlotId,
        css_clamp, derive_aspect_ratio_known_dimensions, resolve_definite_border_box,
        single_cell_track,
    },
};

#[test]
fn hud_frames_format_and_compare_text_with_zero_allocations() {
    fn render_hp(arena: &mut FrameScratchBytes, hp: u32, max_hp: u32) -> &str {
        let pct = f64::from(hp) * 100.0 / f64::from(max_hp);
        arena.reset_frame();
        let text = arena
            .write_fmt(format_args!("HP: {hp}/{max_hp} ({pct:.1}%)"))
            .unwrap();
        arena.resolve(&[], text).unwrap()
    }

    let mut arena = FrameScratchBytes::with_capacity(64);
    let mut leaf = CachedLeafText::with_capacity(64);
    let warm = render_hp(&mut arena, 1000, 1000);
    assert_eq!(warm, "HP: 1000/1000 (100.0%)");
    assert!(leaf.update_if_changed(warm));
    let info = allocation_counter::measure(|| {
        for frame in 1..=1000 {
            let text = render_hp(&mut arena, 1000 - frame, 1000);
            assert!(leaf.update_if_changed(text));
            assert!(!leaf.update_if_changed(text));
        }
    });
    assert_eq!(
        info.count_total, 0,
        "allocations across 1,000 warmed HUD frames: {info:?}"
    );
    assert_eq!(
        info.count_current, 0,
        "buffer frees across warmed HUD frames: {info:?}"
    );
    assert_eq!(leaf.as_bytes(), b"HP: 0/1000 (0.0%)");
}

#[test]
fn scratch_checks_utf8_ranges_and_rolls_back_failed_formatting() {
    struct BrokenFormat;

    impl fmt::Display for BrokenFormat {
        fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("partial")?;
            Err(fmt::Error)
        }
    }

    let mut arena = FrameScratchBytes::with_capacity(32);
    let rom = "é HUD".as_bytes();
    let from_rom = StrRef::from_rom(0, 2).unwrap();
    let from_scratch = arena.push_str("生命").unwrap();
    assert!(!from_rom.is_scratch());
    assert_eq!(from_scratch.offset, STR_REF_SCRATCH_BIT);
    assert_eq!(arena.resolve(rom, from_rom), Some("é"));
    assert_eq!(arena.resolve(rom, from_scratch), Some("生命"));
    assert_eq!(arena.resolve(rom, StrRef::from_rom(1, 1).unwrap()), None);
    assert_eq!(
        arena.resolve(rom, StrRef::from_rom(3, u32::MAX).unwrap()),
        None
    );
    assert_eq!(
        arena.resolve(rom, StrRef::from_scratch(0, 1).unwrap()),
        None
    );
    assert_eq!(StrRef::from_rom(STR_REF_SCRATCH_BIT, 0), None);
    assert_eq!(StrRef::from_scratch(STR_REF_SCRATCH_BIT, 0), None);

    assert_eq!(arena.write_fmt(format_args!("before {BrokenFormat}")), None);
    assert_eq!(arena.resolve(rom, from_scratch), Some("生命"));
    let empty = arena.push_str("").unwrap();
    assert_eq!(empty.byte_offset(), "生命".len());
    assert_eq!(arena.resolve(rom, empty), Some(""));
    arena.reset_frame();
    assert_eq!(arena.resolve(rom, from_scratch), None);
    assert_eq!(arena.resolve(rom, from_rom), Some("é"));
}

#[test]
fn public_direction_and_packed_slots_have_stable_representations() {
    assert_eq!(size_of::<Direction>(), 1);
    assert_eq!([Direction::Ltr as u8, Direction::Rtl as u8], [0, 1]);
    assert!(!Direction::default().is_rtl());
    assert!(Direction::Rtl.is_rtl());
    assert_ne!(
        TypeId::of::<Direction>(),
        TypeId::of::<taffy::style::Direction>()
    );
    let mut tree = UiTree::new();
    let rtl: layout::Direction = Direction::Rtl;
    tree.set_root_language(rtl, None);
    assert_eq!(tree.root_direction(), rtl);

    assert_eq!(size_of::<StrRef>(), 8);
    assert_eq!(size_of::<InkSlotId>(), 4);
    assert_eq!(size_of::<NodeTypographySlots>(), 8);
    assert_eq!(size_of::<ThemeScopeId>(), 2);
    assert_eq!(size_of::<ThemeScopeEntry>(), 56);
    assert_eq!(size_of::<LayoutNodeFlags>(), 4);
    assert_eq!(LayoutNodeFlags::all().bits().count_ones(), 20);
    assert_eq!(size_of::<CompactAxisSizing>(), 4);
    assert_eq!(size_of::<Option<NonZeroU32>>(), 4);
}

#[test]
fn ink_slots_round_trip_four_tags_and_the_gradient_dynamic_bit() {
    let schema = TokenSchemaId(255);
    let slot = TokenSlotId(u16::MAX);
    let rgba = InkSlotId::from_static_rgba(u32::MAX);
    let token = InkSlotId::from_token(schema, slot);
    let dynamic = InkSlotId::from_dynamic_slot(u32::MAX);
    let gradient = InkSlotId::from_gradient(u32::MAX, false);
    let dynamic_gradient = InkSlotId::from_gradient(u32::MAX, true);

    assert_eq!(
        [
            rgba.0 >> 30,
            token.0 >> 30,
            dynamic.0 >> 30,
            gradient.0 >> 30
        ],
        [0, 1, 2, 3]
    );
    assert!(rgba.is_static());
    assert!(token.is_token());
    assert!(dynamic.is_dynamic());
    assert!(gradient.is_gradient());
    assert!(dynamic_gradient.is_gradient());
    assert!(!dynamic_gradient.is_dynamic());
    assert_eq!(rgba.pool_index(), 0x3fff_ffff);
    assert_eq!(dynamic.pool_index(), 0x3fff_ffff);
    assert_eq!(token.as_token(), Some((schema, slot)));
    assert_eq!(gradient.gradient_slot(), Some((false, 0x1fff_ffff)));
    assert_eq!(dynamic_gradient.gradient_slot(), Some((true, 0x1fff_ffff)));
    assert_eq!(gradient.0 ^ dynamic_gradient.0, 1 << 29);
    assert_eq!(dynamic.bloom_bit(), 1 << 63);
    assert_eq!(dynamic_gradient.bloom_bit(), 0);
    assert_eq!(token.gradient_slot(), None);
    assert_eq!(gradient.as_token(), None);
}

fn scope(ctx: u16, parent: Option<ThemeScopeId>, overridden_schemas: [u64; 4]) -> ThemeScopeEntry {
    ThemeScopeEntry {
        ctx: ThemeContextId(ctx),
        parent,
        overridden_schemas,
        theme_baseline: NodeTypographySlots::default(),
        paint_dynamic_subs: None,
    }
}

#[test]
fn lexical_frames_switch_nested_themes_without_per_node_state() {
    let mut pool = ThemeScopePool::default();
    let root = pool.insert(scope(1, None, [0; 4])).unwrap();
    let panel = pool
        .insert(scope(2, Some(root), [0, 1 << 1, 0, 0]))
        .unwrap();
    let card_a = pool
        .insert(scope(3, Some(panel), [0, 0, 0, 1 << 63]))
        .unwrap();
    let card_b = pool
        .insert(scope(4, Some(panel), [0, 0, 0, 1 << 63]))
        .unwrap();
    let frame_a = LexicalScopeFrame::with_local_scopes(panel, Box::new([card_a])).unwrap();
    let frame_b = LexicalScopeFrame::with_local_scopes(panel, Box::new([card_b])).unwrap();
    assert_eq!(frame_a.resolve(2), None);
    assert!(pool.get(panel).unwrap().overrides_schema(TokenSchemaId(65)));
    assert!(pool.get(panel).unwrap().masks_all(&[0, 1 << 1, 0, 0]));
    assert!(!pool.get(panel).unwrap().masks_all(&[0, 1 << 1, 0, 1 << 63]));

    let baseline = NodeTypographySlots {
        metrics_id: 7,
        color_ink: InkSlotId::from_static_rgba(9),
    };
    pool.set_baseline(panel, baseline);
    assert_eq!(pool.get(panel).unwrap().theme_baseline, baseline);
    let work = allocation_counter::measure(|| {
        let body_without_themes = LexicalScopeFrame::new(root);
        assert_eq!(body_without_themes.resolve(0), Some(root));
        assert_eq!(body_without_themes.resolve(1), None);
        assert_eq!(frame_a.resolve(0), Some(panel));
        assert_eq!(
            pool.switch_context(card_a, ThemeContextId(5)),
            Some(ThemeContextId(3))
        );
        for (frame, expected_card) in [(&frame_a, 5), (&frame_b, 4)] {
            let id = frame.resolve(1).unwrap();
            assert_eq!(
                pool.context_for_schema(id, TokenSchemaId(255)),
                Some(ThemeContextId(expected_card))
            );
            assert_eq!(
                pool.context_for_schema(id, TokenSchemaId(65)),
                Some(ThemeContextId(2))
            );
            assert_eq!(
                pool.context_for_schema(id, TokenSchemaId(0)),
                Some(ThemeContextId(1))
            );
        }
        assert_eq!(
            pool.switch_context(panel, ThemeContextId(6)),
            Some(ThemeContextId(2))
        );
        assert_eq!(
            pool.context_for_schema(card_a, TokenSchemaId(65)),
            Some(ThemeContextId(6))
        );
    });
    assert_eq!(work.count_total, 0);
    assert_eq!(pool.remove_leaf(panel), None);
    assert!(
        pool.insert(scope(7, Some(ThemeScopeId(u16::MAX)), [0; 4]))
            .is_none()
    );

    let mut flags = LayoutNodeFlags::empty();
    assert!(flags.mark_subtree_uses_theme_geom());
    assert!(!flags.mark_subtree_uses_theme_geom());
    assert!(flags.contains(LayoutNodeFlags::SUBTREE_USES_THEME_GEOM));
}

#[test]
fn metrics_inherit_and_deduplicate_with_token_provenance() {
    let authored_size = MetricField::Token(TokenSchemaId(7), TokenSlotId(19));
    let parent = TextMetrics {
        font_size: authored_size,
        lang: MetricField::Literal(Some(42)),
        ..Default::default()
    };
    let child = TextMetrics {
        font_numeric: MetricField::Literal(true),
        ..Default::default()
    };
    let merged = child.inherit(parent, LayoutNodeFlags::OVERRIDE_FONT_NUMERIC);
    assert_eq!(merged.font_size, authored_size);
    assert_eq!(merged.lang, parent.lang);
    assert_eq!(merged.font_numeric, MetricField::Literal(true));
    let mut pool = TextMetricsPool::default();
    let index = pool.intern(merged).unwrap();
    assert_eq!(pool.get(index), Some(&merged));
    let work = allocation_counter::measure(|| assert_eq!(pool.intern(merged), Some(index)));
    assert_eq!(work.count_total, 0);
    let parent_slots = NodeTypographySlots {
        metrics_id: pool.intern(parent).unwrap(),
        color_ink: InkSlotId::from_static_rgba(2),
    };
    let child_slots = NodeTypographySlots {
        metrics_id: pool.intern(child).unwrap(),
        color_ink: InkSlotId::from_dynamic_slot(3),
    };
    assert_ne!(parent_slots.metrics_id, index);
    let overrides = LayoutNodeFlags::OVERRIDE_FONT_NUMERIC;
    assert_eq!(
        pool.inherit(child_slots, parent_slots, overrides),
        Some(NodeTypographySlots {
            metrics_id: index,
            color_ink: parent_slots.color_ink,
        })
    );
    assert_eq!(
        pool.inherit(
            child_slots,
            parent_slots,
            overrides | LayoutNodeFlags::OVERRIDE_COLOR
        ),
        Some(NodeTypographySlots {
            metrics_id: index,
            color_ink: child_slots.color_ink,
        })
    );
    assert_eq!(
        pool.intern(TextMetrics {
            line_height: MetricField::Literal(f32::NAN),
            ..merged
        }),
        None
    );
    // Node-local Length::Calc handles must not alias across nodes in the global TextMetricsPool.
    let mut style_a = fret_core::NodeStyle::default();
    let _ = style_a.apply_property("width", &fret_core::UiValue::from("calc(1rem + 2px)"));
    let local_calc = style_a.width;
    assert!(matches!(local_calc, fret_core::layout::Length::Calc(_)));
    assert_eq!(
        pool.intern(TextMetrics {
            font_size: MetricField::Literal(local_calc),
            ..merged
        }),
        None
    );

    let mut leaf = TextLeafPayload {
        truncate: true,
        max_lines: 2.try_into().ok(),
        ..Default::default()
    };
    assert!(leaf.cached_text.update_if_changed("label"));
    assert_eq!(leaf.max_lines.unwrap().get(), 2);
    assert!(leaf.truncate);
}

#[test]
fn split_and_axis_helpers_preserve_geometry_and_finite_dimensions() {
    assert_eq!(css_clamp(90.0, 20.0, 10.0), 90.0);
    assert_eq!(css_clamp(10.0, f32::NAN, 90.0), 10.0);
    assert_eq!(
        resolve_definite_border_box(Some(45.0), None, 80.0, 50.0, 60.0),
        45.0
    );
    assert_eq!(
        resolve_definite_border_box(None, Some(f32::NAN), 80.0, 50.0, 60.0),
        60.0
    );
    assert_eq!(
        resolve_definite_border_box(None, None, f32::INFINITY, 50.0, f32::INFINITY),
        50.0
    );
    let mut known = [None; 2];
    let sizing = AspectRatioSizing {
        ratio: Some(2.0),
        pending_flex_main_fraction: true,
        preferred_external: Some(30.0),
        ..Default::default()
    };
    derive_aspect_ratio_known_dimensions(sizing, [Some(200.0), None], &mut known);
    assert_eq!(known, [None; 2]);
    known[0] = Some(80.0);
    derive_aspect_ratio_known_dimensions(sizing, [Some(200.0), None], &mut known);
    assert_eq!(known, [Some(80.0), Some(40.0)]);

    let exact = f32::from_bits(100.0_f32.to_bits() + 3);
    let packed = CompactAxisSizing::pack_f28(CompactAxisSizing::TAG_PX, exact);
    assert_eq!(packed.tag(), CompactAxisSizing::TAG_PX);
    assert_eq!(packed.unpack_f28(), 100.0);
    assert_eq!(
        CompactAxisSizing::pack_f28(CompactAxisSizing::TAG_PX, f32::NEG_INFINITY).unpack_f28(),
        0.0
    );
    // Forged raw +Inf / NaN f28 bit pattern must sanitize to 0.0.
    assert_eq!(CompactAxisSizing(0x3ff0_0000).unpack_f28(), 0.0);
    // NaN on auto axis must not bypass aspect-ratio derivation.
    let mut nan_known = [Some(80.0), Some(f32::NAN)];
    derive_aspect_ratio_known_dimensions(
        AspectRatioSizing {
            ratio: Some(2.0),
            ..Default::default()
        },
        [Some(200.0), None],
        &mut nan_known,
    );
    assert_eq!(nan_known, [Some(80.0), Some(40.0)]);
    // Large opposing offsets cancel before subtracting from x_split (matches §7.2 blueprint).
    let cancel_frame = SplitScopeFrame::enter(
        200.0,
        SplitScopeConfig {
            ratio: 0.5,
            min_split: 0.0,
            max_split: 200.0,
            min_field: 0.0,
            leaf_min: 0.0,
        },
    );
    assert_eq!(
        cancel_frame.descend(1.0e10).resolve_lead_width(-1.0e10),
        100.0
    );
    let packed = CompactAxisSizing::from_pool(u32::MAX, true);
    assert_eq!(packed.tag(), CompactAxisSizing::TAG_POOL);
    assert_eq!(packed.pool_slot(), (true, CALC_POOL_INDEX_MASK as usize));
    let token = (TokenSchemaId(255), TokenSlotId(u16::MAX));
    assert_eq!(
        CompactAxisSizing::from_token(token.0, token.1).token_slot(),
        Some(token)
    );
    let mut columns = AxisSizingColumns::default();
    let tags = [CompactAxisSizing::TAG_PX, CompactAxisSizing::TAG_PERCENT];
    let id = columns
        .push(tags, [exact.to_bits(), 100.0_f32.to_bits()])
        .unwrap();
    assert_eq!(columns.get(id).unwrap().1[0], exact.to_bits());
    assert!(columns.set(id, tags, [0; 2]));
    assert_eq!(columns.get(id), Some((tags, [0; 2])));
    assert!(!columns.set(u32::MAX, tags, [0; 2]));

    assert_eq!(
        single_cell_track(AxisSizing::Fit, true, true, false),
        AUTO_TRACK_SLICE
    );
    assert_eq!(
        single_cell_track(AxisSizing::Fr(1.0), false, true, false),
        CLAMPED_FIT_TRACK_SLICE
    );
    assert_eq!(
        single_cell_track(AxisSizing::Auto, false, false, true),
        MINMAX_ZERO_FR1_TRACK_SLICE
    );

    let content = SplitScopeFrame::resolve_content_box_width(300.0, 14.0, 6.0, 20.0);
    let frame = SplitScopeFrame::enter(
        content,
        SplitScopeConfig {
            ratio: 0.75,
            min_split: 80.0,
            max_split: 230.0,
            min_field: 90.0,
            leaf_min: 12.0,
        },
    );
    assert_eq!(frame.descend(20.0).resolve_lead_width(25.0), 125.0);
    assert_eq!(frame.resolve_lead_width(400.0), 12.0);
    assert!(
        frame
            .descend(-f32::MAX)
            .resolve_lead_width(-f32::MAX)
            .is_finite()
    );
    let mut pool = SplitCachePool::default();
    let first = pool.allocate();
    let second = pool.allocate();
    let cleared = Cell::new(0);
    let clear = || cleared.set(cleared.get() + 1);
    assert!(pool.sync_child(first, Some(frame), clear));
    assert!(!pool.sync_child(first, Some(frame), clear));
    assert!(pool.sync_child(second, Some(frame), clear));
    assert!(pool.sync_child(first, None, clear));
    assert!(!pool.sync_child(first, None, clear));
    assert_eq!(cleared.get(), 3);
}

#[test]
fn exit_resources_are_reclaimed_only_after_all_tracks_settle() {
    let mut themes = ThemeScopePool::default();
    let scope_id = themes.insert(scope(1, None, [0; 4])).unwrap();
    // Shared exiting snapshots protect the leaf scope via retain/release reference counting.
    assert!(themes.retain(scope_id));
    assert!(themes.retain(scope_id));
    assert_eq!(themes.remove_leaf(scope_id), None);
    assert!(themes.release(scope_id));
    assert_eq!(themes.remove_leaf(scope_id), None);
    assert!(themes.release(scope_id));
    assert!(!themes.release(scope_id));
    let ink = InkSlotId::from_dynamic_slot(7);
    let mut exits = ExitingSnapshotQueue::with_limit(1).unwrap();
    let exit = exits.push((scope_id, ink), 2).unwrap();
    assert_eq!(exits.push((scope_id, ink), 1), Err((scope_id, ink)));
    assert!(exits.set_remaining_tracks(exit, 1));
    assert!(!exits.set_remaining_tracks(exit, 1));
    assert!(!exits.set_remaining_tracks(exit, 2));
    assert_eq!(exits.reclaim_finished().next(), None);
    assert_eq!(exits.snapshots().copied().next(), Some((scope_id, ink)));
    assert!(themes.get(scope_id).is_some());

    assert!(exits.set_remaining_tracks(exit, 0));
    assert_eq!(exits.snapshots().count(), 1);
    let info = allocation_counter::measure(|| {
        let (reclaimed_scope, reclaimed_ink) = exits.reclaim_finished().next().unwrap();
        assert_eq!((reclaimed_scope, reclaimed_ink), (scope_id, ink));
        assert!(themes.remove_leaf(reclaimed_scope).is_some());
        assert!(themes.get(reclaimed_scope).is_none());
        assert!(exits.reclaim_finished().next().is_none());
        let new_scope = themes.insert(scope(2, None, [0; 4])).unwrap();
        assert_eq!(new_scope, reclaimed_scope);
        let next_exit = exits.push((new_scope, ink), 1).unwrap();
        assert_ne!(next_exit, exit);
        assert!(!exits.set_remaining_tracks(exit, 0));
        assert_eq!(exits.reclaim_finished().next(), None);
    });
    assert_eq!(info.count_total, 0);
}

#[test]
fn ledger_quarantines_monotonically_and_retries_rollback_at_frame_prepare() {
    let limits = ModRuntimeUsage {
        offscreen_layers: 4,
        dynamic_ink_slots: 64,
        dynamic_gradient_slots: 16,
        dynamic_clamp_calc_slots: 32,
        total_anim_tracks: 32,
        font_atlas_bytes: 8 << 20,
        texture_atlas_bytes: 16 << 20,
    };
    let breaches = [
        ModRuntimeUsage {
            offscreen_layers: 5,
            ..limits
        },
        ModRuntimeUsage {
            dynamic_ink_slots: 65,
            ..limits
        },
        ModRuntimeUsage {
            dynamic_gradient_slots: 17,
            ..limits
        },
        ModRuntimeUsage {
            dynamic_clamp_calc_slots: 33,
            ..limits
        },
        ModRuntimeUsage {
            total_anim_tracks: 33,
            ..limits
        },
        ModRuntimeUsage {
            font_atlas_bytes: u64::MAX,
            ..limits
        },
        ModRuntimeUsage {
            texture_atlas_bytes: u64::MAX,
            ..limits
        },
    ];
    for breach in breaches {
        assert!(!breach.fits_within(limits));
        assert!(!breach.fits_within(ModRuntimeUsage::default()));
        assert!(ModRuntimeUsage::default().fits_within(limits));
        let mut ledger = ModRuntimeLedger::new(limits);
        let should_not_run = || -> Result<(), &str> { panic!("unexpected rollback") };
        assert_eq!(ledger.record_usage(limits), ModRuntimeState::Active);
        assert_eq!(ledger.prepare_frame(should_not_run), Ok(None));
        assert_eq!(ledger.record_usage(breach), ModRuntimeState::Quarantined);
        assert_eq!(
            ledger.record_usage(ModRuntimeUsage::default()),
            ModRuntimeState::Quarantined
        );
        assert_eq!(
            ledger.prepare_frame(|| Err("rollback unavailable")),
            Err("rollback unavailable")
        );
        assert_eq!(ledger.state(), ModRuntimeState::Quarantined);

        let rolled_back = Cell::new(false);
        let warning = ledger
            .prepare_frame(|| {
                rolled_back.set(true);
                Ok::<(), &str>(())
            })
            .unwrap()
            .unwrap();
        assert!(rolled_back.get());
        assert_eq!(warning.code, "W603");
        assert_eq!(warning.usage, breach);
        assert_eq!(warning.limits, limits);
        assert_eq!(ledger.state(), ModRuntimeState::RolledBack);
        assert_eq!(ledger.record_usage(breach), ModRuntimeState::RolledBack);
        assert_eq!(ledger.prepare_frame(should_not_run), Ok(None));
    }
}
