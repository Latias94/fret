use allocation_counter::measure;
use fret_core::{
    ActionId, ChangeSource, DirtyFlags, EventKind, FocusMode, NodeKind, NodeStyle, SeatId,
    Transform2d, UiTree,
    behaviors::{Layer, LayerKind, PortalClip, PortalModal},
    layout::{AlignItems, FlexDirection, LayoutPass, Length, RootSizing, Size, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    runtime::{
        InkSlotId, LayoutNodeFlags as Flags, LexicalScopeFrame, MetricField, TextLeafPayload,
        TextMetrics, ThemeContextId, ThemeMetricValue, ThemeScopeDiff, TokenSchemaId, TokenSlotId,
    },
    semantics::{SemanticsActions, SemanticsFlags},
    text::{
        Alignment, FontStyle, FontWeight, LineHeight, OverflowWrap, ResolvedTextStyle, TextContent,
        TextLayoutCache, TextOverflow, TextStyle, WhiteSpace,
    },
    tree::ThemeLayoutProperty,
};
use fret_render::{Color, DrawCmd, DrawList, Isolation, PositionedGlyph};
use smallvec::SmallVec;

#[test]
fn warmed_frame_scratch_updates_long_live_text_in_place() {
    let mut tree = UiTree::new();
    let label = tree.spawn(NodeKind::Text("initial".into()), NodeStyle::default());
    let prefix = "A multibyte HUD reading: 地図と生命力 ";
    let format = |tree: &mut UiTree, sample| {
        tree.begin_frame();
        tree.format_into_scratch(format_args!("{prefix}{sample:04}"))
            .unwrap()
    };
    let first = format(&mut tree, 0);
    assert!(tree.set_node_text_from_scratch(label, first));
    tree.clear_dirty();

    let work = measure(|| {
        for sample in 1..=1_000 {
            let handle = format(&mut tree, sample);
            assert!(tree.set_node_text_from_scratch(label, handle));
            tree.clear_dirty();
            assert!(!tree.set_node_text_from_scratch(label, handle));
            assert!(tree.dirty_flags(label).is_empty());
        }
    });
    assert_eq!(work.count_total, 0, "{work:?}");
    assert_eq!(work.count_current, 0, "{work:?}");
    let expected = format!("{prefix}1000");
    tree.begin_frame();
    assert_eq!(
        tree.semantic_node(label).unwrap().label.as_deref(),
        Some(expected.as_str())
    );
    assert!(
        matches!(tree.text_content(label), Some(TextContent::Plain(value)) if value == expected)
    );

    tree.set_text_authoritative(label, "initial").unwrap();
    assert!(matches!(
        tree.text_content(label),
        Some(TextContent::Plain("initial"))
    ));
    assert!(tree.dirty_flags(label).contains(DirtyFlags::LAYOUT));
}

#[test]
fn intrinsic_measurement_and_glyphs_use_the_retained_scratch_text() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Text("a".into()), NodeStyle::default());
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let view = ViewportMetrics::new([1000.0, 100.0]);
    let mut render = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(view).with_text(&mut text, 1.0));
        extract_draw_list(tree, node, &mut text, &mut paint, 1.0, &mut list);
        (tree.bounds(node).unwrap().width, list.glyphs().len())
    };
    let (one, glyphs) = render(&mut tree);
    assert_eq!(glyphs, 1);
    let long = "abcdefghijklmnopqrstuvwxyz1234567890";
    let value = tree.push_scratch_str(long).unwrap();
    assert!(tree.set_node_text_from_scratch(node, value));
    tree.begin_frame();
    assert_eq!(render(&mut tree), (one * long.len() as f32, long.len()));
}

#[test]
fn warmed_scratch_text_with_collapsed_whitespace_allocates_nothing() {
    let mut tree = UiTree::new();
    let label = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
    tree.node_mut(label)
        .unwrap()
        .set_text_style(Some(TextStyle::default().with(|style| {
            style.white_space = WhiteSpace::Normal;
        })))
        .unwrap();
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut frame = |tree: &mut UiTree, width| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([width, 64.0])).with_text(&mut text, 1.0));
        extract_draw_list(tree, label, &mut text, &mut paint, 1.0, &mut list);
        tree.clear_dirty();
        let glyphs: SmallVec<[PositionedGlyph; 7]> = list.glyphs().iter().copied().collect();
        assert!(!glyphs.is_empty());
        (tree.bounds(label).unwrap(), glyphs)
    };
    let update = |tree: &mut UiTree, value| {
        tree.begin_frame();
        let handle = tree
            .format_into_scratch(format_args!("HP:  {value:03}"))
            .unwrap();
        assert!(tree.set_node_text_from_scratch(label, handle));
    };
    for value in 0..16 {
        update(&mut tree, value);
        frame(&mut tree, 512.0);
    }
    let allocation = measure(|| {
        for value in 16..128 {
            update(&mut tree, value);
            frame(&mut tree, 512.0);
        }
    });
    assert_eq!(allocation.count_total, 0, "{allocation:?}");

    let fast = frame(&mut tree, 512.0);
    let wrapped = frame(&mut tree, 48.0);
    assert!(wrapped.0.height > fast.0.height);
    tree.set_text_authoritative(label, "HP: 127").unwrap();
    assert_eq!(frame(&mut tree, 512.0), fast);
    assert_eq!(frame(&mut tree, 48.0), wrapped);
}

#[test]
fn an_exit_snapshot_revokes_routes_and_holds_the_branch_until_the_last_track() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let outgoing = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let button = NodeStyle::default().with(|style| {
        style.width = Length::Px(30.0);
        style.height = Length::Px(20.0);
        style.focus_mode = FocusMode::All;
    });
    let child = tree
        .spawn_child(outgoing, NodeKind::Text("outgoing".into()), button.clone())
        .unwrap();
    let sibling = tree
        .spawn_child(surface, NodeKind::Text("incoming".into()), button)
        .unwrap();
    let view = ViewportMetrics::new([100.0, 100.0]);
    tree.layout(LayoutPass::new(view));
    assert!(tree.set_focus_in(surface, child));
    let command = tree
        .capture_command_context(surface, SeatId::PRIMARY, Some(child))
        .unwrap();
    let previous = tree.bounds(child).unwrap();
    let access_id = tree.semantics_id(child);
    tree.set_event_actions(child, &[(EventKind::Click, ActionId(1))]);
    assert!(tree.trigger(child, &EventKind::Click, ChangeSource::Programmatic));

    assert!(tree.reserve_exit_snapshots(1));
    let snapshot = tree.begin_exit_snapshot(outgoing, 2).unwrap();
    assert!(tree.is_exiting_snapshot(outgoing));
    assert!(tree.is_exiting_snapshot(child));
    assert!(!tree.is_exiting_snapshot(sibling));
    assert!(tree.is_painted(child));
    assert!(!tree.is_available(child));
    assert_ne!(
        tree.hit_test(surface, [previous.x + 1.0, previous.y + 1.0]),
        Some(child)
    );
    assert_ne!(tree.focused(), Some(child));
    assert!(!command.is_valid_in(&tree));
    assert!(tree.pending_actions().is_empty());
    assert!(!tree.trigger(child, &EventKind::Click, ChangeSource::Programmatic));
    assert!(!tree.semantic_action_allowed(surface, child, SemanticsActions::FOCUS));
    assert!(
        tree.semantics_projection()
            .flags(child)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert_eq!(tree.node_for_semantics_id(access_id), None);

    tree.layout(LayoutPass::new(view));
    assert_eq!(tree.bounds(child), Some(previous));
    assert_eq!(tree.bounds(sibling).unwrap().y, 0.0);
    assert!(tree.set_exit_snapshot_remaining_tracks(snapshot, 1));
    tree.begin_frame();
    assert!(tree.kind(outgoing).is_some());
    assert!(tree.set_exit_snapshot_remaining_tracks(snapshot, 0));
    tree.begin_frame();
    assert!(tree.kind(outgoing).is_none());
    assert!(tree.kind(child).is_none());
    assert!(!tree.set_exit_snapshot_remaining_tracks(snapshot, 0));
}

#[test]
fn inline_exit_paint_and_isolation_stay_pinned_when_the_parent_moves() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.flex_direction = FlexDirection::Column),
    );
    let spacer = tree
        .spawn_child(
            surface,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.height = Length::Px(10.0)),
        )
        .unwrap();
    let parent = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let outgoing = tree
        .spawn_child(
            parent,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(48.0);
                style.height = Length::Px(26.0);
                style.background = Color::WHITE;
                style.isolation = Isolation::Isolate;
            }),
        )
        .unwrap();
    let child = tree
        .spawn_child(
            outgoing,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(12.0);
                style.height = Length::Px(8.0);
                style.margin.start = Length::Px(5.0);
                style.background = Color::BLACK;
            }),
        )
        .unwrap();
    let view = ViewportMetrics::new([120.0, 100.0]);
    tree.layout(LayoutPass::new(view));
    let [frozen, child_bounds] = [outgoing, child].map(|id| tree.bounds(id).unwrap());
    let parent_y = tree.bounds(parent).unwrap().y;
    assert!(tree.reserve_exit_snapshots(1));
    tree.begin_exit_snapshot(outgoing, 1).unwrap();
    tree.node_mut(spacer)
        .unwrap()
        .edit_style(|style| style.height = Length::Px(34.0))
        .unwrap();
    tree.layout(LayoutPass::new(view));
    assert_ne!(tree.bounds(parent).unwrap().y, parent_y);

    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        surface,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let [
        DrawCmd::PushLayer { bounds, .. },
        DrawCmd::SdfQuad {
            bounds: outgoing, ..
        },
        DrawCmd::SdfQuad { bounds: child, .. },
        DrawCmd::PopLayer,
    ] = list.commands()
    else {
        panic!(
            "expected an isolated exit branch, got {:?}",
            list.commands()
        );
    };
    assert_eq!([*bounds, *outgoing, *child], [frozen, frozen, child_bounds]);
}

#[test]
fn scope_switch_prunes_combined_schema_masks_and_reuses_work_storage() {
    let mut tree = UiTree::new();
    let [first, second, local_a, local_b] = [10, 11, 12, 13].map(ThemeContextId);
    let [a, b] = [2, 3].map(TokenSchemaId);
    let slot = TokenSlotId(0);
    let mask_a = [1 << a.0, 0, 0, 0];
    let mask_b = [1 << b.0, 0, 0, 0];
    let both = [mask_a[0] | mask_b[0], 0, 0, 0];
    for (ctx, values) in [
        (first, [20., 30.]),
        (second, [40., 50.]),
        (local_a, [60., 70.]),
        (local_b, [80., 90.]),
    ] {
        for (schema, size) in [a, b].into_iter().zip(values) {
            assert!(tree.set_theme_metric_token(
                ctx,
                schema,
                slot,
                ThemeMetricValue::Length(Length::Px(size))
            ));
        }
    }
    let style = NodeStyle::default().with(|style| {
        style.flex_direction = FlexDirection::Column;
        style.align_items = AlignItems::START;
        style.height = Length::Px(20.);
    });
    let root = tree.spawn(NodeKind::Box, style.clone());
    let outer = tree.mount_theme_scope(root, first, both).unwrap();
    let open = tree
        .spawn_child(root, NodeKind::Box, style.clone())
        .unwrap();
    let a_host = tree
        .spawn_child(root, NodeKind::Box, style.clone())
        .unwrap();
    let a_scope = tree.mount_theme_scope(a_host, local_a, mask_a).unwrap();
    let partial = tree
        .spawn_child(a_host, NodeKind::Box, style.clone())
        .unwrap();
    let b_host = tree
        .spawn_child(a_host, NodeKind::Box, style.clone())
        .unwrap();
    tree.mount_theme_scope(b_host, local_b, mask_b).unwrap();
    let masked = tree
        .spawn_child(b_host, NodeKind::Box, style.clone())
        .unwrap();
    let frame_root = tree.spawn(NodeKind::Box, style.clone());
    let frame = LexicalScopeFrame::with_local_scopes(outer, Box::from([a_scope])).unwrap();
    assert!(tree.bind_node_theme_frame(frame_root, &frame, 1));
    let repeated = tree.spawn_child(frame_root, NodeKind::Box, style).unwrap();
    for (node, schema) in [(open, a), (partial, b), (masked, a), (repeated, b)] {
        assert!(tree.bind_node_layout_token(
            node,
            ThemeLayoutProperty::Width,
            Some((schema, slot))
        ));
    }
    assert!(
        !tree
            .node_layout_flags(root)
            .contains(Flags::USES_LAYOUT_TOKEN)
    );
    assert!(
        tree.node_layout_flags(root)
            .contains(Flags::SUBTREE_USES_THEME_GEOM)
    );
    assert_eq!(tree.node_theme_context(repeated), Some(local_a));
    assert_eq!(tree.node_theme_context_for_schema(masked, a), Some(local_a));
    assert_eq!(tree.node_theme_context_for_schema(masked, b), Some(local_b));

    let view = ViewportMetrics::new([240.0, 200.0]);
    let diff = ThemeScopeDiff {
        layout: both,
        ..ThemeScopeDiff::default()
    };
    let switch = |tree: &mut UiTree, ctx| {
        tree.clear_dirty();
        assert!(tree.switch_theme_scope(outer, ctx, diff));
        for node in [open, partial, repeated] {
            assert!(tree.dirty_flags(node).contains(DirtyFlags::LAYOUT));
        }
        assert!(tree.dirty_flags(masked).is_empty());
    };
    let widths = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(view));
        [open, partial, masked, repeated].map(|node| tree.bounds(node).unwrap().width)
    };
    let states = [
        (second, [40., 50., 60., 50.]),
        (first, [20., 30., 60., 30.]),
    ];
    assert_eq!(widths(&mut tree), states[1].1);
    for (context, expected) in states {
        switch(&mut tree, context);
        assert_eq!(widths(&mut tree), expected);
    }
    for _ in 0..32 {
        for (context, expected) in states {
            let allocation = measure(|| switch(&mut tree, context));
            assert_eq!(allocation.count_total, 0, "{allocation:?}");
            assert_eq!(widths(&mut tree), expected);
        }
    }
}

#[test]
fn portal_geometry_uses_lexical_tokens_and_the_presentation_root() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let owner = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let fixed = NodeStyle::default().with(|style| {
        style.width = Length::Px(100.0);
        style.height = Length::Px(60.0);
    });
    let panel = tree
        .spawn_child(surface, NodeKind::Box, fixed.clone())
        .unwrap();
    let portal = tree.spawn_child(owner, NodeKind::Box, fixed).unwrap();
    let [light, dark, panel_context] = [10, 11, 12].map(ThemeContextId);
    let schema = TokenSchemaId(2);
    let slot = TokenSlotId(0);
    let mask = [1 << schema.0, 0, 0, 0];
    for (context, width) in [(light, 24.0), (dark, 48.0), (panel_context, 80.0)] {
        assert!(tree.set_theme_metric_token(
            context,
            schema,
            slot,
            ThemeMetricValue::Length(Length::Px(width))
        ));
    }
    let scope = tree.mount_theme_scope(owner, light, mask).unwrap();
    tree.mount_theme_scope(panel, panel_context, mask).unwrap();
    assert!(tree.bind_node_layout_token(portal, ThemeLayoutProperty::Width, Some((schema, slot))));
    let view = ViewportMetrics::new([240.0, 200.0]);
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(view).for_root(surface, RootSizing::Surface))
    };
    layout(&mut tree);
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    tree.open_portal(
        host,
        Layer::new(portal, LayerKind::Persistent),
        None,
        None,
        SeatId::PRIMARY,
    )
    .unwrap();
    layout(&mut tree);
    assert_eq!(tree.parent(portal), Some(owner));
    assert_eq!(tree.bounds(portal).unwrap().width, 24.0);

    tree.clear_dirty();
    assert!(tree.switch_theme_scope(
        scope,
        dark,
        ThemeScopeDiff {
            layout: mask,
            ..Default::default()
        }
    ));
    assert!(tree.dirty_flags(portal).contains(DirtyFlags::LAYOUT));
    assert!(tree.dirty_flags(panel).is_empty());
    layout(&mut tree);
    let outgoing = tree.bounds(portal).unwrap();
    assert_eq!(outgoing.width, 48.0);

    assert!(tree.reserve_exit_snapshots(1));
    let exit = tree.begin_exit_snapshot(owner, 1).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(portal), Some(outgoing));
    assert_eq!(tree.portal_host(portal), Some(host));
    assert!(!tree.is_available(portal));
    assert!(tree.cancel_exit_snapshot(exit));
    layout(&mut tree);
    assert!(tree.is_available(portal));
}

#[test]
fn anchored_portal_keeps_its_exit_paint_and_retires_interaction() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel = tree
        .spawn_child(
            surface,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(120.0);
                style.height = Length::Px(100.0);
            }),
        )
        .unwrap();
    let owner = tree
        .spawn_child(panel, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let button = NodeStyle::default().with(|style| {
        style.width = Length::Px(28.0);
        style.height = Length::Px(20.0);
        style.focus_mode = FocusMode::All;
    });
    let opener = tree
        .spawn_child(owner, NodeKind::Box, button.clone())
        .unwrap();
    let portal = tree
        .spawn_child(
            owner,
            NodeKind::Box,
            button.with(|style| {
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    let view = ViewportMetrics::new([240.0, 200.0]);
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(view).for_root(surface, RootSizing::Surface))
    };
    layout(&mut tree);
    let host = tree
        .capture_portal_host(surface, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    tree.open_portal(
        host,
        Layer::new(portal, LayerKind::Persistent),
        Some(opener),
        None,
        SeatId::PRIMARY,
    )
    .unwrap();
    layout(&mut tree);
    let center = |id| {
        let bounds = tree.visual_bounds(id).unwrap();
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
    };
    let targets = [opener, portal].map(|id| (id, center(id), tree.semantics_id(id)));
    for (id, point, access) in targets {
        assert_eq!(tree.hit_test(surface, point), Some(id));
        assert_eq!(tree.node_for_semantics_id(access), Some(id));
    }
    assert!(tree.set_focus_in(surface, portal));

    let mut list = DrawList::new();
    let mut paint = PaintCache::new();
    let mut text = TextLayoutCache::new();
    let mut extract = |tree: &UiTree| {
        extract_draw_list(tree, surface, &mut text, &mut paint, 1.0, &mut list);
        let transforms = list
            .commands()
            .iter()
            .filter_map(|command| match *command {
                DrawCmd::PushTransform(id) => list.transform(id).copied(),
                _ => None,
            })
            .collect::<Vec<_>>();
        (list.commands().to_vec(), transforms)
    };
    let live = extract(&tree);
    assert!(
        live.0.iter().any(
            |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE)
        )
    );

    assert!(tree.reserve_exit_snapshots(1));
    let exit = tree.begin_exit_snapshot(owner, 1).unwrap();
    tree.node_mut(panel)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(80.0))
        .unwrap();
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            translate: [24.0, 10.0],
            ..Default::default()
        })
        .unwrap();
    layout(&mut tree);
    let (commands, transforms) = extract(&tree);
    assert!(
        commands.iter().any(
            |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE)
        )
    );
    let clips = |commands: &[DrawCmd]| {
        commands
            .iter()
            .filter_map(|command| match command {
                DrawCmd::PushClip(clip) => Some(*clip),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(clips(&commands), clips(&live.0));
    assert_eq!(transforms.last(), live.1.last());
    for (id, point, access) in targets {
        assert_ne!(tree.hit_test(surface, point), Some(id));
        assert_ne!(tree.focused(), Some(id));
        assert!(!tree.set_focus_in(surface, id));
        assert_eq!(tree.node_for_semantics_id(access), None);
        assert!(
            tree.semantics_projection()
                .flags(id)
                .contains(SemanticsFlags::HIDDEN)
        );
    }

    assert!(tree.set_exit_snapshot_remaining_tracks(exit, 0));
    tree.begin_frame();
    assert!(tree.kind(portal).is_none());
}

#[test]
fn clearing_the_last_typography_override_remeasures_descendant_text() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.align_items = AlignItems::START),
    );
    let label = tree
        .spawn_child(root, NodeKind::Text("WW".into()), NodeStyle::default())
        .unwrap();
    let view = ViewportMetrics::new([240.0, 100.0]);
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut frame = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(view).with_text(&mut text, 1.0));
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        (tree.bounds(label).unwrap(), list.glyphs()[0].key.size_px_q4)
    };
    let default = frame(&mut tree);
    let metrics = TextMetrics {
        font_size: MetricField::Literal(Length::Px(32.0)),
        ..TextMetrics::default()
    };
    let ink = InkSlotId::default();
    assert!(tree.set_node_typography(root, metrics, ink, Flags::OVERRIDE_FONT_SIZE));
    assert!(frame(&mut tree).0.width > default.0.width);
    tree.clear_dirty();

    assert!(tree.set_node_typography(root, TextMetrics::default(), ink, Flags::empty()));
    assert!(
        tree.dirty_flags(label)
            .contains(DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y)
    );
    assert_eq!(frame(&mut tree), default);

    assert!(tree.set_node_typography_reset(root, true));
    tree.clear_dirty();
    assert!(tree.set_node_typography_reset(root, false));
    assert!(
        tree.dirty_flags(label)
            .contains(DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y)
    );
}

#[test]
fn typography_projects_all_fields_and_reset_uses_the_host_baseline() {
    use std::num::NonZeroU16;

    let mut tree = UiTree::new();
    let [light, dark] = [10, 11].map(ThemeContextId);
    let schema = TokenSchemaId(2);
    let slot = TokenSlotId(0);
    let mask = [1 << schema.0, 0, 0, 0];
    for (context, rem) in [(light, 1.0), (dark, 2.0)] {
        assert!(tree.set_theme_metric_token(
            context,
            schema,
            slot,
            ThemeMetricValue::Length(Length::Rem(rem))
        ));
    }
    tree.register_theme_font_family(3, "Ahem");
    tree.register_theme_locale(4, "ja");

    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let scope = tree.mount_theme_scope(root, light, mask).unwrap();
    let host_ink = InkSlotId::from_token(schema, TokenSlotId(5));
    let flags = Flags::OVERRIDE_COLOR
        | Flags::OVERRIDE_FONT_FAMILY
        | Flags::OVERRIDE_FONT_SIZE
        | Flags::OVERRIDE_FONT_WEIGHT
        | Flags::OVERRIDE_LINE_HEIGHT
        | Flags::OVERRIDE_TEXT_ALIGN
        | Flags::OVERRIDE_FONT_STYLE
        | Flags::OVERRIDE_FONT_NUMERIC
        | Flags::OVERRIDE_LETTER_SPACING
        | Flags::OVERRIDE_LANG
        | Flags::OVERRIDE_OVERFLOW_WRAP;
    use MetricField::{Literal, Token};
    assert!(tree.set_node_typography(
        root,
        TextMetrics {
            font_family: Literal(3),
            font_size: Token(schema, slot),
            font_weight: Literal(650.),
            line_height: Literal(1.25),
            text_align: Literal(Alignment::Center),
            font_style: Literal(FontStyle::Italic),
            font_numeric: Literal(true),
            letter_spacing: Literal(Length::Px(-0.5)),
            lang: Literal(Some(4)),
            overflow_wrap: Literal(OverflowWrap::Anywhere),
        },
        host_ink,
        flags
    ));
    let branch = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let branch_ink = InkSlotId::from_static_rgba(19);
    assert!(tree.set_node_typography(
        branch,
        TextMetrics {
            font_size: Literal(Length::Px(40.)),
            ..TextMetrics::default()
        },
        branch_ink,
        Flags::OVERRIDE_FONT_SIZE | Flags::OVERRIDE_COLOR
    ));
    let inherit = tree
        .spawn_child(
            branch,
            NodeKind::Text("inherit".into()),
            NodeStyle::default(),
        )
        .unwrap();
    let reset = tree
        .spawn_child(branch, NodeKind::Text("reset".into()), NodeStyle::default())
        .unwrap();
    assert!(tree.set_node_typography_reset(reset, true));
    assert!(tree.set_node_text_leaf_options(
        reset,
        TextLeafPayload {
            truncate: true,
            max_lines: NonZeroU16::new(2),
            ..TextLeafPayload::default()
        }
    ));
    assert_eq!(tree.node_typography_ink(inherit), Some(branch_ink));
    assert_eq!(tree.node_typography_ink(reset), Some(host_ink));

    let view = ViewportMetrics::new([300.0, 200.0]);
    let layout = |tree: &mut UiTree, expected: f32, check_inherit: bool| {
        let mut visited = [false; 2];
        let mut measure = |id, _: &NodeKind, style: ResolvedTextStyle<'_>, _, _| {
            if id == reset || id == inherit {
                visited[usize::from(id == reset)] = true;
                assert_eq!(style.font_family.as_str(), "Ahem");
                assert_eq!(style.font_size, if id == reset { expected } else { 40. });
                assert_eq!(style.font_weight, FontWeight::new(650.));
                assert_eq!(style.line_height, LineHeight::FontSizeRelative(1.25));
                assert_eq!(style.alignment, Alignment::Center);
                assert_eq!(style.font_style, FontStyle::Italic);
                assert!(style.tabular_nums);
                assert_eq!(style.letter_spacing, -0.5);
                assert_eq!(style.locale.map(|locale| locale.as_str()), Some("ja"));
                assert_eq!(style.overflow_wrap, OverflowWrap::Anywhere);
                assert_eq!(
                    style.max_lines.map(|lines| lines.get()),
                    (id == reset).then_some(2)
                );
                assert_eq!(
                    style.text_overflow,
                    if id == reset {
                        TextOverflow::Ellipsis
                    } else {
                        TextOverflow::Clip
                    }
                );
            }
            Size {
                width: style.font_size,
                height: style.font_size,
            }
        };
        tree.layout(LayoutPass::new(view).with_measure(&mut measure));
        assert!(visited[1]);
        assert!(!check_inherit || visited[0]);
    };
    layout(&mut tree, 16., true);
    tree.clear_dirty();
    assert!(tree.switch_theme_scope(
        scope,
        dark,
        ThemeScopeDiff {
            metrics: mask,
            ..Default::default()
        }
    ));
    assert!(tree.dirty_flags(reset).contains(DirtyFlags::LAYOUT));
    assert!(tree.dirty_flags(inherit).is_empty());
    layout(&mut tree, 32., false);
}

#[test]
fn cancelling_a_snapshot_restores_layout_and_invalidates_old_receipts() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let button = NodeStyle::default().with(|style| {
        style.width = Length::Px(30.0);
        style.height = Length::Px(20.0);
        style.focus_mode = FocusMode::All;
    });
    let first = tree
        .spawn_child(surface, NodeKind::Box, button.clone())
        .unwrap();
    let next = tree.spawn_child(surface, NodeKind::Box, button).unwrap();
    let view = ViewportMetrics::new([100.0, 100.0]);
    tree.layout(LayoutPass::new(view));
    let initial = tree.bounds(next).unwrap();
    let access = tree.semantics_id(first);
    let context = tree
        .capture_command_context(surface, SeatId::PRIMARY, Some(first))
        .unwrap();
    assert!(tree.reserve_exit_snapshots(1));
    let old = tree.begin_exit_snapshot(first, 1).unwrap();
    assert!(tree.begin_exit_snapshot(next, 1).is_none());
    tree.layout(LayoutPass::new(view));
    assert_eq!(tree.bounds(next).unwrap().y, 0.0);
    assert!(tree.cancel_exit_snapshot(old));
    assert!(!tree.set_exit_snapshot_remaining_tracks(old, 0));
    tree.begin_frame();
    tree.layout(LayoutPass::new(view));
    assert_eq!(tree.bounds(next), Some(initial));
    assert!(tree.is_available(first));
    assert_eq!(tree.node_for_semantics_id(access), None);
    assert_eq!(
        tree.node_for_semantics_id(tree.semantics_id(first)),
        Some(first)
    );
    assert!(!context.is_valid_in(&tree));
    assert_ne!(tree.begin_exit_snapshot(first, 1), Some(old));
}

#[test]
fn set_text_color_overrides_inherited_theme_scope_foreground() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree
        .spawn_child(root, NodeKind::Text("Heading".into()), NodeStyle::default())
        .unwrap();
    let inherited = Color::from_srgb8(0xEC, 0xEC, 0xEC, 0xFF);
    let override_ink = Color::from_srgb8(0x11, 0x77, 0xCC, 0xFF);
    tree.node_mut(root)
        .unwrap()
        .set_text_color(inherited)
        .unwrap();
    assert!(tree.project_node_typography(root, TextMetrics::default(), Flags::OVERRIDE_COLOR));
    assert_eq!(tree.node_foreground(child), inherited);

    tree.node_mut(child)
        .unwrap()
        .set_text_color(override_ink)
        .unwrap();
    assert_eq!(tree.node_foreground(child), override_ink);
    assert_eq!(tree.node_foreground(root), inherited);
}

#[test]
fn text_input_emits_authored_change_event_with_draft_and_suppresses_secrets() {
    use std::sync::Arc;

    use fret_core::{
        DispatchOptions, EventKind, InputEvent, UiValue,
        semantics::{SemanticsFlags, SemanticsNode},
        text::TextEditConfig,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let focusable = NodeStyle::default().with(|style| {
        style.focus_mode = FocusMode::All;
    });
    let plain = tree
        .spawn_child(root, NodeKind::Text("".into()), focusable.clone())
        .unwrap();
    let secret = tree
        .spawn_child(root, NodeKind::Text("".into()), focusable)
        .unwrap();
    tree.set_text_input(plain, Some(TextEditConfig::default()));
    tree.set_text_input(secret, Some(TextEditConfig::default()));
    tree.node_mut(secret)
        .unwrap()
        .set_semantics(Some(
            SemanticsNode::default().with(|node| node.flags = SemanticsFlags::SECRET),
        ))
        .unwrap();
    let owner = Arc::new(());
    tree.set_authored_event_handlers(
        plain,
        &[(EventKind::named("change"), 1)],
        Arc::downgrade(&owner),
    );
    tree.set_authored_event_handlers(
        secret,
        &[(EventKind::named("change"), 2)],
        Arc::downgrade(&owner),
    );

    assert!(tree.set_focus_in(root, plain));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("hi".into()),
        DispatchOptions::default(),
    );
    let events = tree.take_authored_events();
    assert!(events.iter().any(|(_, event)| {
        event.handler == 1
            && event.source == plain
            && matches!(event.payload.as_ref(), Some(UiValue::Str(text)) if &**text == "hi")
    }));

    assert!(tree.set_focus_in(root, secret));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("pw".into()),
        DispatchOptions::default(),
    );
    let events = tree.take_authored_events();
    assert!(!events.iter().any(|(_, event)| event.handler == 2));
}
