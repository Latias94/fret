#![forbid(unsafe_code)]

use fret_base::{
    BandInsert, NodePool, PoolChange, ReadingAnchor, ScrollAnchor, SegmentTree, SizeModel,
    VirtualAxis, VirtualAxisError, VirtualFocus,
};
use fret_core::{FocusMode, NodeKind, NodeStyle, SeatId, UiTree};

fn variable(sizes: &[f64]) -> VirtualAxis {
    VirtualAxis::new(
        sizes.len(),
        1,
        SizeModel::Variable(SegmentTree::new(sizes.to_vec()).unwrap()),
    )
    .unwrap()
}

#[test]
fn reading_anchor_stays_in_a_shortened_band() {
    let before = variable(&[20.0, 80.0, 100.0]);
    let anchor = ReadingAnchor::capture(&before, 75.0, 20.0, ScrollAnchor::Start, 1, "row");
    let after = variable(&[20.0, 10.0, 100.0]);
    let offset = anchor.restore(&after, 20.0, Some(1));
    assert_eq!(after.lookup(offset), 1);
    assert!((20.0..30.0).contains(&offset));
}

#[test]
fn same_key_refresh_preserves_lease_and_semantics_but_recycling_retires_both() {
    let mut tree = UiTree::new();
    let mut pool = NodePool::default();
    pool.reconcile_revision(&mut tree, ["target"], 1, |_, _| {});
    let node = pool.get(&"target").unwrap();
    let lease = pool.slot_token(&"target").unwrap();
    let semantic = tree.semantics_id(node);

    let mut calls = 0;
    pool.reconcile_revision(&mut tree, ["target"], 2, |tree, event| {
        assert!(matches!(event, PoolChange::Bind { key: &"target", node: refreshed, previous: Some(&"target") } if refreshed == node));
        let _ = tree.node_mut(node).unwrap().set_text("Updated target");
        calls += 1;
    });
    pool.reconcile_revision(&mut tree, ["target"], 2, |_, _| calls += 1);
    assert_eq!(calls, 1);
    assert_eq!(pool.resolve_slot(&tree, &"target", lease), Some(node));
    assert_eq!(tree.semantics_id(node), semantic);

    for key in ["replacement", "target"] {
        pool.reconcile_revision(&mut tree, [key], 2, |_, _| {});
        assert_eq!(pool.get(&key), Some(node));
        assert_eq!(pool.resolve_slot(&tree, &key, lease), None);
    }
    assert_ne!(tree.semantics_id(node), semantic);
}

#[test]
fn nested_pool_rebinds_retired_slots_at_the_same_content_revision() {
    let mut tree = UiTree::new();
    let mut outer = NodePool::default();
    outer.reconcile(&mut tree, ["page-a"], |_, _| {});
    let parent = outer.get(&"page-a").unwrap();
    let mut cells = NodePool::default();
    cells.reconcile_revision(&mut tree, ["cell"], 7, |_, _| {});
    let cell = cells.get(&"cell").unwrap();
    tree.append_child(parent, cell).unwrap();
    let original = cells.slot_token(&"cell").unwrap();
    assert_eq!(cells.resolve_slot(&tree, &"cell", original), Some(cell));

    outer.reconcile(&mut tree, ["page-b"], |_, _| {});
    assert_eq!(outer.get(&"page-b"), Some(parent));
    assert_eq!(cells.resolve_slot(&tree, &"cell", original), None);
    let semantic_id = tree.semantics_id(cell);

    let mut binds = 0;
    let allocations = allocation_counter::measure(|| {
        cells.reconcile_revision(&mut tree, ["cell"], 7, |_, event| {
            assert!(matches!(event, PoolChange::Bind { key: &"cell", node, previous: Some(&"cell") } if node == cell));
            binds += 1;
        });
    });
    assert_eq!(binds, 1);
    assert_eq!(allocations.count_total, 0);
    let current = cells.slot_token(&"cell").unwrap();
    assert_ne!(current, original);
    assert_eq!(cells.resolve_slot(&tree, &"cell", original), None);
    assert_eq!(cells.resolve_slot(&tree, &"cell", current), Some(cell));
    assert_eq!(tree.semantics_id(cell), semantic_id);

    let allocations = allocation_counter::measure(|| {
        cells.reconcile_revision(&mut tree, ["cell"], 7, |_, _| binds += 1);
    });
    assert_eq!(binds, 1);
    assert_eq!(allocations.count_total, 0);
}

#[test]
fn two_phase_focus_is_per_seat_and_rejects_stale_slot_and_owner() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let collection = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let other = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for node in [collection, other] {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    let mut pool = NodePool::default();
    let mut focus = VirtualFocus::default();
    let secondary = SeatId(7);
    assert!(focus.request(&mut tree, surface, collection, SeatId::PRIMARY, "alpha"));
    assert!(focus.request(&mut tree, surface, collection, secondary, "beta"));
    let first = focus.get(SeatId::PRIMARY).unwrap().sequence;
    assert!(focus.request(&mut tree, surface, collection, SeatId::PRIMARY, "alpha"));
    assert_ne!(focus.get(SeatId::PRIMARY).unwrap().sequence, first);

    let mut window = |keys: &[&'static str], pool: &mut NodePool<_>| {
        pool.reconcile(&mut tree, keys.iter().copied(), |tree, change| {
            if let PoolChange::Bind { node, .. } = change {
                tree.append_child(collection, node).unwrap();
            }
        });
    };
    window(&["alpha", "beta"], &mut pool);
    let alpha = pool.slot_token(&"alpha").unwrap();
    let beta = pool.slot_token(&"beta").unwrap();
    window(&["gamma", "beta"], &mut pool);
    window(&["alpha", "beta"], &mut pool);
    assert!(tree.set_focus_for_seat(surface, SeatId::PRIMARY, other));
    let primary = focus.get(SeatId::PRIMARY).unwrap();
    assert_eq!(primary.resolve_slot(&tree, collection, &pool, alpha), None);
    assert!(!primary.is_current(&tree, collection));
    let secondary = focus.get(secondary).unwrap();
    assert_eq!(
        secondary.resolve_slot(&tree, collection, &pool, beta),
        pool.get(&"beta")
    );
}

#[test]
fn two_phase_focus_rejects_ownership_and_presentation_gaps() {
    for presentation_gap in [false, true] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let owner = tree
            .spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let other = tree
            .spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap();
        for node in [owner, other] {
            tree.set_control_focus_mode(node, Some(FocusMode::All));
        }
        let mut focus = VirtualFocus::default();
        let seat = SeatId::PRIMARY;
        assert!(focus.request(&mut tree, surface, owner, seat, "target"));
        if presentation_gap {
            for active in [false, true] {
                let _ = tree.dispatch(
                    surface,
                    fret_core::InputEvent::WindowFocus(active),
                    Default::default(),
                );
                focus.note_surface_presentation_changed(surface);
            }
        } else {
            for node in [other, owner] {
                assert!(tree.set_focus_for_seat(surface, seat, node));
            }
        }
        assert_eq!(tree.focused_for_seat(seat), Some(owner));
        assert!(!focus.get(seat).unwrap().is_current(&tree, owner));
        assert!(focus.request(&mut tree, surface, owner, seat, "target"));
        assert!(focus.get(seat).unwrap().is_current(&tree, owner));
    }
}

#[derive(Copy, Clone, Debug)]
enum UiOp {
    Append(u8),
    Prepend(u8),
    Reverse,
    RemoveCurrent,
    ResizeCurrent(u8),
    ReadAt(u8),
    Tail,
}

fn replay(ops: &[UiOp]) -> Result<(), &'static str> {
    const VIEWPORT: f64 = 15.0;
    let mut rows = vec![(0_u32, 10.0), (1, 11.0), (2, 12.0)];
    let mut axis = variable(&[10.0, 11.0, 12.0]);
    let mut offset = 4.0;
    for (step, &op) in ops.iter().enumerate() {
        let key = u32::try_from(step).unwrap() + 3;
        let current = axis.lookup(offset);
        let reading = rows.get(current).map(|&(key, _)| {
            ReadingAnchor::capture(&axis, offset, VIEWPORT, ScrollAnchor::End, current, key)
        });
        let old_order = rows.clone();
        let old_limit = axis.scroll_limit(VIEWPORT);
        match op {
            UiOp::Append(size) => {
                let size = f64::from(size) + 1.0;
                rows.push((key, size));
                axis.append(BandInsert::Variable(&[size])).unwrap();
            }
            UiOp::Prepend(size) => {
                let size = f64::from(size) + 1.0;
                rows.insert(0, (key, size));
                let mut frame = axis.begin_frame(offset, VIEWPORT, ScrollAnchor::Start);
                axis.prepend(BandInsert::Variable(&[size]), &mut frame)
                    .unwrap();
            }
            UiOp::Reverse | UiOp::RemoveCurrent if !rows.is_empty() => {
                if matches!(op, UiOp::Reverse) {
                    rows.reverse();
                } else {
                    rows.remove(current);
                }
                let heights: Vec<_> = rows.iter().map(|row| row.1).collect();
                axis = variable(&heights);
            }
            UiOp::ResizeCurrent(size) if !rows.is_empty() => {
                let size = f64::from(size) + 1.0;
                rows[current].1 = size;
                axis.resize(current, size).unwrap();
            }
            _ => {}
        }
        let mut prefixes = vec![0.0];
        for &(_, size) in &rows {
            prefixes.push(prefixes.last().unwrap() + size);
        }
        let total = *prefixes.last().unwrap();
        let limit = (total - VIEWPORT).max(0.0);
        for (index, &prefix) in prefixes.iter().enumerate() {
            if axis.prefix(index) != prefix || axis.lookup(prefix) != index {
                return Err("incremental prefix or lookup differs from linear sums");
            }
        }
        offset = match op {
            UiOp::Tail => limit,
            UiOp::ReadAt(raw) => f64::from(raw).min(limit),
            _ => reading.as_ref().map_or(0.0, |reading| {
                let new_position = |key| rows.iter().position(|row| row.0 == key);
                let resolved = new_position(reading.key)
                    .or_else(|| {
                        old_order
                            .iter()
                            .skip(current + 1)
                            .find_map(|row| new_position(row.0))
                    })
                    .or_else(|| {
                        old_order[..current]
                            .iter()
                            .rev()
                            .find_map(|row| new_position(row.0))
                    });
                reading.restore(&axis, VIEWPORT, resolved)
            }),
        };
        if !(0.0..=limit).contains(&offset)
            || old_limit > 0.0
                && reading.as_ref().is_some_and(|anchor| anchor.at_tail)
                && !matches!(op, UiOp::ReadAt(_))
                && offset != limit
        {
            return Err("anchor is out of range or detached from the tail");
        }
        let frame = axis.begin_frame(offset, VIEWPORT, ScrollAnchor::Start);
        let sticky = [0, 3, 6]
            .into_iter()
            .filter(|index| *index < rows.len())
            .collect::<Vec<_>>();
        let mut pins: Vec<_> = [0, rows.len().saturating_sub(1)]
            .into_iter()
            .filter(|index| *index < rows.len())
            .collect();
        let all = axis.plan(&frame, 3, &sticky, &pins);
        pins.extend(all.sticky.map(|header| header.index));
        let required = all
            .visible
            .clone()
            .chain(pins)
            .collect::<std::collections::BTreeSet<_>>();
        let plan = axis
            .plan_budgeted(
                &frame,
                3,
                &sticky,
                &[0, rows.len().saturating_sub(1)],
                required.len(),
            )
            .unwrap();
        let actual: Vec<_> = plan.indices().collect();
        if actual.len() != required.len()
            || !actual.iter().all(|index| required.contains(index))
            || plan.sticky != all.sticky
        {
            return Err("overscan displaced or duplicated a required slot");
        }
    }
    Ok(())
}

#[test]
fn virtual_geometry_ui_ops_match_a_linear_oracle_and_shrink_failures() {
    for seed in 1..=16_u32 {
        let mut state = seed;
        let ops: Vec<_> = (0..96)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let size = (state >> 25) as u8;
                match (state >> 11) % 7 {
                    0 => UiOp::Append(size),
                    1 => UiOp::Prepend(size),
                    2 => UiOp::Reverse,
                    3 => UiOp::RemoveCurrent,
                    4 => UiOp::ResizeCurrent(size),
                    5 => UiOp::ReadAt(size),
                    _ => UiOp::Tail,
                }
            })
            .collect();
        if let Err(error) = replay(&ops) {
            let mut minimal = ops;
            let mut chunk = minimal.len().div_ceil(2);
            while chunk > 0 {
                if let Some(shorter) = (0..minimal.len()).step_by(chunk).find_map(|start| {
                    let candidate = minimal[..start]
                        .iter()
                        .chain(&minimal[(start + chunk).min(minimal.len())..])
                        .copied()
                        .collect::<Vec<_>>();
                    replay(&candidate).is_err().then_some(candidate)
                }) {
                    minimal = shorter;
                } else {
                    chunk /= 2;
                }
            }
            panic!("{error}: {minimal:?}");
        }
    }
}

#[test]
fn failed_tail_append_and_overbudget_plan_do_not_publish_partial_changes() {
    let mut axis = variable(&[1.0, 2.0]);
    assert_eq!(
        axis.append(BandInsert::Variable(&[f64::MAX, f64::MAX])),
        Err(VirtualAxisError::Overflow)
    );
    assert_eq!((axis.item_count(), axis.total_size()), (2, 3.0));
    axis.append(BandInsert::Variable(&[3.0])).unwrap();
    assert_eq!(axis.total_size(), 6.0);
    let frame = axis.begin_frame(1.0, 2.0, ScrollAnchor::Start);
    assert_eq!(axis.plan_budgeted(&frame, 3, &[], &[0, 2], 2), Err(3));
}
