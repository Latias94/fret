use virtualizer::{Align, IndexEmitter, Rect, Virtualizer, VirtualizerOptions};
use virtualizer_adapter::Controller;

#[test]
fn integer_prefixes_stay_strict_and_exact_through_repeated_point_resizes() {
    let initial = [3, u32::MAX, 1, 7, 2, u32::MAX, 31];
    let mut sizes = initial;
    let mut axis = Virtualizer::new(VirtualizerOptions::new(initial.len(), move |i| initial[i]));

    for turn in 0..512 {
        for (index, size) in [
            (1, 1),
            (5, 1 + turn),
            (1, u32::MAX),
            (5, u32::MAX),
            (3, 1 + turn),
            (3, initial[3]),
        ] {
            sizes[index] = size;
            axis.resize_item(index, size);

            let mut prefix = 0;
            for (index, size) in sizes.into_iter().enumerate() {
                let end = prefix + u64::from(size);
                assert!(end > prefix);
                assert_eq!(axis.item_start(index), Some(prefix));
                assert_eq!(axis.item_end(index), Some(end));
                assert_eq!(axis.index_at_offset(prefix), Some(index));
                assert_eq!(axis.index_at_offset(end - 1), Some(index));
                prefix = end;
            }
            assert_eq!(axis.total_size(), prefix);
        }
        assert_eq!(
            axis.total_size(),
            initial.into_iter().map(u64::from).sum::<u64>()
        );
    }
}

#[test]
fn cross_extent_does_not_pack_indexes_into_lanes() {
    let mut axis = Virtualizer::new(VirtualizerOptions::new(12, |_| 10));
    for cross in [10, 40, 80] {
        axis.set_scroll_rect(Rect { main: 20, cross });
        assert_eq!(axis.visible_range().as_inclusive(), Some(0..=1));
        assert_eq!(axis.item_start(4), Some(40));
        assert_eq!(axis.total_size(), 120);
    }
}

#[test]
fn extractor_retains_pins_but_reports_their_natural_positions() {
    let options = VirtualizerOptions::new(12, |_| 10)
        .with_overscan(1)
        .with_range_extractor(Some(|range, emit: &mut dyn FnMut(usize)| {
            let mut emitter = IndexEmitter::new(range, emit);
            emitter.emit_pinned(0);
            emitter.emit_overscanned();
            emitter.emit_pinned(11);
        }));
    let axis = Virtualizer::new(options);
    let mut items = Vec::new();
    for scroll in [30, 35] {
        axis.collect_virtual_items_for(scroll, 10, &mut items);
        let indexes: Vec<_> = items.iter().map(|item| item.index).collect();
        let expected = if scroll == 30 {
            vec![0, 2, 3, 4, 11]
        } else {
            vec![0, 2, 3, 4, 5, 11]
        };
        assert_eq!(indexes, expected);
        assert_eq!((items[0].start, items[0].end()), (0, 10));
        assert_eq!(items.last().unwrap().start, 110);
    }
}

#[test]
fn adapter_restores_first_visible_key_while_end_alignment_is_one_shot() {
    let mut controller = Controller::new(VirtualizerOptions::new_with_key(5, |_| 10, |i| i + 1));
    controller
        .virtualizer_mut()
        .set_viewport_and_scroll_clamped(15, 0);
    assert_eq!(controller.scroll_to_index(4, Align::End, 0), 35);
    let anchor = controller.capture_first_visible_anchor().unwrap();
    assert_eq!((anchor.key, anchor.offset_in_viewport), (4, 5));

    controller.virtualizer_mut().set_count(6);
    controller.virtualizer_mut().measure_unadjusted(5, 25);
    assert!(controller.apply_anchor(&anchor, |key| Some(key - 1)));
    assert_eq!(controller.virtualizer().scroll_offset(), 35);
    assert_eq!(controller.virtualizer().max_scroll_offset(), 60);
    assert_eq!(controller.scroll_to_index(5, Align::End, 1), 60);

    controller.virtualizer_mut().set_count(7);
    assert_eq!(controller.virtualizer().scroll_offset(), 60);
    assert_eq!(controller.virtualizer().max_scroll_offset(), 70);
}
