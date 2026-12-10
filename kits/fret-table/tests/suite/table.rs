use std::collections::HashSet;

use fret_core::{SeatId, UiValue};
use fret_data::ValueKey;
use fret_table::{
    Aggregation, ColumnDef, ColumnGroup, ColumnGroupChild, ColumnPin, Filter, GroupValue,
    HeaderKind, MarqueeTarget, Row, RowKey, RowPredicate, ScrollAnchor, SelectionMode, SortColumn,
    SortDirection, Table, TableError, TableMarquee, TableRowKey, TableWindow, WindowRequest,
};

#[test]
fn a_resized_row_above_the_view_preserves_its_start_anchor() {
    let mut table = Table::default();
    table
        .set_rows(["a", "b", "c", "d"].map(Row::new).into())
        .unwrap();
    assert!(table.set_row_height(20.0));
    let request = WindowRequest {
        viewport: [100.0, 20.0],
        scroll: [0.0, 22.0],
        ..Default::default()
    };
    assert_eq!(
        table.window(request).rows[0].row.key,
        TableRowKey::Data("b".into())
    );
    assert!(table.resize_row("a", Some(35.5)));
    let window = table.window(request);
    assert_eq!(window.scroll[1], 37.5);
    assert_eq!(window.rows[0].row.key, TableRowKey::Data("b".into()));
    assert_eq!(window.rows[0].y, -2.0);
    assert_eq!(window.content_size[1], 95.5);
}

#[test]
fn a_same_frame_scroll_uses_new_sizes_and_a_shrunk_anchor_stays_in_its_row() {
    let mut table = Table::default();
    table.set_row_height(20.0);
    table
        .set_rows(["a", "b", "c", "d", "e"].map(Row::new).into())
        .unwrap();
    let request = WindowRequest {
        viewport: [100.0, 20.0],
        scroll: [0.0, 35.0],
        ..Default::default()
    };
    let first = table.window(request);
    assert_eq!(first.rows[0].row.key, TableRowKey::Data("b".into()));
    assert!(table.resize_row("b", Some(10.0)));
    let shrunk = table.window(request);
    assert_eq!(shrunk.scroll[1], 30.0_f64.next_down());
    assert_eq!(shrunk.rows[0].row.key, first.rows[0].row.key);

    assert!(table.resize_row("a", Some(40.0)));
    let scrolled = table.window(WindowRequest {
        scroll: [0.0, 46.0],
        ..request
    });
    assert_eq!(scrolled.scroll[1], 46.0);
    assert_eq!(scrolled.rows[0].row.key, first.rows[0].row.key);
    assert_eq!(scrolled.rows[0].y, -6.0);
}

#[test]
fn reading_anchor_survives_prepend_sort_and_filtering_a_variable_row() {
    let mut table = Table::default();
    assert!(table.set_row_height(20.0));
    let dataset = |keys: &[&str]| {
        keys.iter()
            .map(|&key| record(key, &[("name", text(key))]))
            .collect()
    };
    table.set_rows(dataset(&["b", "d", "e", "f", "g"])).unwrap();
    assert!(table.resize_row("d", Some(32.0)));
    let request = WindowRequest {
        viewport: [100.0, 15.0],
        scroll: [0.0, 26.0],
        ..Default::default()
    };
    let initial = table.window(request);
    assert_eq!(initial.rows[0].row.key, TableRowKey::Data("d".into()));
    assert_eq!(initial.rows[0].y, -6.0);
    table
        .set_rows(dataset(&["c", "b", "d", "e", "f", "g"]))
        .unwrap();
    let prepended = table.window(WindowRequest {
        scroll: initial.scroll,
        ..request
    });
    assert_eq!(prepended.scroll[1], 46.0);
    table.set_sort(vec![SortColumn {
        column: "name".into(),
        direction: SortDirection::Descending,
    }]);
    let _ = table.row_order();
    let sorted = table.window(WindowRequest {
        scroll: prepended.scroll,
        ..request
    });
    assert_eq!(sorted.scroll[1], 66.0);
    assert_eq!(sorted.rows[0].row.key, TableRowKey::Data("d".into()));
    table.set_filters(vec![Filter::Contains {
        column: "name".into(),
        text: "c".into(),
    }]);
    let filtered = table.window(WindowRequest {
        scroll: sorted.scroll,
        ..request
    });
    assert_eq!(filtered.rows[0].row.key, TableRowKey::Data("c".into()));
    assert_eq!(filtered.scroll[1], 5.0);
}

#[test]
fn expansion_overrides_survive_filtering_but_not_removal_and_reinsertion() {
    let mut table = Table::default();
    let records = || {
        let parent = record("parent", &[("group", text("set"))]);
        let mut child = Row::new("child");
        child.parent = Some("parent".into());
        vec![parent, child]
    };
    table.set_rows(records()).unwrap();
    table.set_group_by(Some("group".into()));
    assert!(table.set_expanded(group("set"), false));
    assert!(table.set_expanded(TableRowKey::Data("parent".into()), true));
    table.set_filters(vec![Filter::Contains {
        column: "group".into(),
        text: "hidden".into(),
    }]);
    table.set_rows(records()).unwrap();
    assert!(table.row_order().is_empty());
    table.set_filters(Vec::new());
    assert!(!table.row_order()[0].expanded);
    assert!(table.set_expanded(group("set"), true));
    assert!(table.row_order()[1].expanded);
    assert!(table.set_expanded(group("set"), false));
    table.set_rows(Vec::new()).unwrap();
    table.set_rows(records()).unwrap();
    assert!(table.row_order()[0].expanded);
    assert!(!table.row_order()[1].expanded);
}

#[test]
fn column_state_round_trips_without_replacing_application_bounds() {
    let mut table =
        Table::new(["a", "b", "c"].map(|key| ColumnDef::new(key, 40.0)).into()).unwrap();
    assert!(table.move_column("c", 0));
    assert!(table.set_column_pin("c", ColumnPin::Right));
    assert!(table.set_column_size("b", 60.5));
    assert!(table.set_column_visible("a", false));
    let saved = serde_json::to_string(&table.column_state()).unwrap();
    let mut bounded = ColumnDef::new("b", 20.0);
    bounded.max_size = 50.0;
    let mut restored = Table::new(vec![
        ColumnDef::new("a", 40.0),
        bounded,
        ColumnDef::new("c", 40.0),
        ColumnDef::new("added", 30.0),
    ])
    .unwrap();
    restored
        .restore_column_state(
            &serde_json::from_str::<Vec<fret_table::ColumnState>>(&saved).unwrap(),
        )
        .unwrap();
    assert_eq!(
        restored
            .columns()
            .iter()
            .map(|column| column.key.as_str())
            .collect::<Vec<_>>(),
        ["c", "a", "b", "added"]
    );
    assert_eq!(restored.column("c").unwrap().pin, ColumnPin::Right);
    assert_eq!(restored.column("b").unwrap().size, 50.0);
    assert!(!restored.column("a").unwrap().visible);
}

fn record(key: &str, cells: &[(&str, UiValue)]) -> Row {
    let mut row = Row::new(key);
    row.cells = cells
        .iter()
        .map(|(col, value)| ((*col).into(), value.clone()))
        .collect();
    row
}

fn text(value: &str) -> UiValue {
    UiValue::Str(value.into())
}

fn data_keys(table: &mut Table) -> Vec<&str> {
    table
        .row_order()
        .iter()
        .filter_map(|row| match &row.key {
            TableRowKey::Data(key) => Some(key.as_str()),
            TableRowKey::Group { .. } => None,
        })
        .collect()
}

fn group(bucket: &str) -> TableRowKey {
    TableRowKey::Group {
        column: "group".into(),
        value: GroupValue::Key(ValueKey::Str(bucket.into())),
    }
}

#[test]
fn filters_stable_multi_sort_and_grouping_compose_with_tree_expansion() {
    let make = |key, bucket, rank, score, label, enabled| {
        record(
            key,
            &[
                ("group", text(bucket)),
                ("rank", UiValue::I64(rank)),
                ("score", UiValue::I64(score)),
                ("label", text(label)),
                ("enabled", UiValue::Bool(enabled)),
            ],
        )
    };
    let mut child = make("leaf", "other", 1, 20, "keep", true);
    child.parent = Some("east".into());
    let mut table = Table::default();
    table
        .set_rows(vec![
            child,
            make("west-b", "west", 2, 4, "keep", true),
            make("east", "east", 3, 7, "parent", true),
            make("west-a", "west", 2, 4, "keep", true),
            make("west-high", "west", 2, 5, "keep", true),
            make("removed", "east", 9, 15, "keep", false),
        ])
        .unwrap();
    table.set_filters(vec![
        Filter::Contains {
            column: "label".into(),
            text: "keep".into(),
        },
        Filter::Equals {
            column: "enabled".into(),
            value: UiValue::Bool(true),
        },
    ]);
    table.set_sort(vec![
        SortColumn {
            column: "rank".into(),
            direction: SortDirection::Descending,
        },
        SortColumn {
            column: "score".into(),
            direction: SortDirection::Descending,
        },
    ]);
    table.set_group_by(Some("group".into()));

    assert_eq!(
        data_keys(&mut table),
        ["east", "west-high", "west-b", "west-a"]
    );
    assert_eq!(table.row_order()[0].key, group("east"));
    let east = &table.row_order()[1];
    assert!(east.has_children && !east.expanded);
    assert!(table.set_expanded(TableRowKey::Data("east".into()), true));
    assert_eq!(
        data_keys(&mut table),
        ["east", "leaf", "west-high", "west-b", "west-a"]
    );
    assert_eq!(table.row_order()[2].depth, 2);
    assert!(table.set_expanded(group("east"), false));
    assert_eq!(data_keys(&mut table), ["west-high", "west-b", "west-a"]);
    assert!(table.set_expanded(group("east"), true));
    assert_eq!(table.row_order()[2].key, TableRowKey::Data("leaf".into()));
}

#[test]
fn sorting_mixed_numbers_does_not_round_large_integer_keys_to_ties() {
    let mut table = Table::default();
    table
        .set_rows(vec![
            record("float", &[("n", UiValue::F64((1_u64 << 53) as f64))]),
            record("higher", &[("n", UiValue::I64((1_i64 << 53) + 1))]),
            record("equal", &[("n", UiValue::I64(1_i64 << 53))]),
            Row::new("missing"),
            record("lowest", &[("n", UiValue::F64(0.25))]),
        ])
        .unwrap();
    let sort = |direction| {
        vec![SortColumn {
            column: "n".into(),
            direction,
        }]
    };
    table.set_sort(sort(SortDirection::Ascending));
    assert_eq!(
        data_keys(&mut table),
        ["lowest", "float", "equal", "higher", "missing"]
    );
    table.set_sort(sort(SortDirection::Descending));
    assert_eq!(
        data_keys(&mut table),
        ["higher", "float", "equal", "lowest", "missing"]
    );
    table.set_group_by(Some("n".into()));
    assert_eq!(
        table
            .row_order()
            .iter()
            .filter(|row| matches!(row.key, TableRowKey::Group { .. }))
            .count(),
        4
    );
}

#[test]
fn invalid_replacements_preserve_the_active_dataset_and_columns() {
    let mut table = Table::new(vec![ColumnDef::new("value", 50.0)]).unwrap();
    table.set_rows(vec![Row::new("good")]).unwrap();
    assert_eq!(
        table.set_rows(vec![Row::new("duplicate"), Row::new("duplicate")]),
        Err(TableError::DuplicateRow("duplicate".into()))
    );
    let mut a = Row::new("a");
    a.parent = Some("b".into());
    assert_eq!(
        table.set_rows(vec![a.clone()]),
        Err(TableError::MissingParent {
            row: "a".into(),
            parent: "b".into(),
        })
    );
    let mut b = Row::new("b");
    b.parent = Some("a".into());
    assert_eq!(table.set_rows(vec![a, b]), Err(TableError::ParentCycle));
    assert_eq!(data_keys(&mut table), ["good"]);
    let mut invalid = ColumnDef::new("bad", 1.0);
    invalid.min_size = 0.0;
    assert_eq!(
        table.set_columns(vec![invalid]),
        Err(TableError::InvalidColumnSize("bad".into()))
    );
    assert_eq!(
        table.set_columns(vec![ColumnDef::new("x", 10.0), ColumnDef::new("x", 20.0)]),
        Err(TableError::DuplicateColumn("x".into()))
    );
    assert_eq!(table.column("value").unwrap().size, 50.0);
}

fn column_keys(window: &TableWindow) -> Vec<&str> {
    window.columns.iter().map(|col| col.key.as_str()).collect()
}

#[test]
fn both_axes_virtualize_large_data_with_pins_fractional_scroll_and_visibility() {
    let mut left = ColumnDef::new("left", 20.0);
    left.pin = ColumnPin::Left;
    let mut right = ColumnDef::new("right", 15.0);
    right.pin = ColumnPin::Right;
    let mut columns = vec![right, left];
    columns.extend((0..1_000).map(|i| ColumnDef::new(format!("c{i}"), 40.0)));
    let mut table = Table::new(columns).unwrap();
    table
        .set_rows((0..100_000).map(|i| Row::new(i.to_string())).collect())
        .unwrap();
    assert!(table.set_row_height(10.5));
    let request = WindowRequest {
        viewport: [115.0, 30.0],
        scroll: [60.5, 2100.0],
        overscan: [1, 1],
        ..WindowRequest::default()
    };
    let window = table.window(request);
    assert_eq!(window.content_size, [40_035.0, 1_050_000.0]);
    assert_eq!(window.column_clip(ColumnPin::None), 20.0..100.0);
    assert_eq!(
        column_keys(&window),
        ["left", "c0", "c1", "c2", "c3", "c4", "right"]
    );
    assert_eq!(window.columns[2].x, -0.5);
    assert_eq!(window.columns[6].x, 100.0);
    assert!(!window.columns[1].visible && window.columns[2].visible);
    assert_eq!(window.rows.len(), 5);
    assert_eq!(window.rows[1].row.key, TableRowKey::Data("200".into()));
    assert_eq!(window.rows[1].y, 0.0);
    assert!(window.rows[1].visible && !window.rows[0].visible);

    assert!(table.set_column_size("c0", 40.25));
    assert!(table.set_column_visible("c2", false));
    assert!(table.set_column_pin("c3", ColumnPin::Right));
    let window = table.window(request);
    assert_eq!(window.column_clip(ColumnPin::None), 20.0..60.0);
    assert_eq!(
        column_keys(&window),
        ["left", "c0", "c1", "c4", "c5", "right", "c3"]
    );
    assert_eq!(window.columns[2].x, -0.25);
    assert_eq!(window.columns[6].x, 75.0);
    assert_eq!(window.content_size[0], 39_995.25);

    let window = table.window(WindowRequest {
        viewport: [10.0, 10.0],
        ..request
    });
    assert_eq!(window.column_clip(ColumnPin::None), 10.0..10.0);
    assert_eq!(column_keys(&window), ["left", "right", "c3"]);
    assert!(window.columns[0].visible);
    assert!(!window.columns[1].visible && !window.columns[2].visible);
}

#[test]
fn point_resize_preserves_prefixes_and_clamps_to_the_column_bounds() {
    let mut first = ColumnDef::new("a", 4.0);
    first.min_size = 5.0;
    first.max_size = 90.0;
    let mut table = Table::new(vec![
        first,
        ColumnDef::new("b", 15.5),
        ColumnDef::new("c", 10.0),
    ])
    .unwrap();
    for i in 0..80 {
        let (request, expected) = match i % 3 {
            0 => (1.0, 5.0),
            1 => (70.25, 70.25),
            _ => (100.0, 90.0),
        };
        table.set_column_size("a", request);
        assert_eq!(table.column("a").unwrap().size, expected);
        let window = table.window(WindowRequest {
            viewport: [10.0, 0.0],
            scroll: [f64::from(expected) + 15.5, 0.0],
            ..WindowRequest::default()
        });
        assert_eq!(column_keys(&window), ["c"]);
        assert_eq!(window.columns[0].x, 0.0);
    }
    assert!(!table.set_column_size("a", f64::NAN));
    assert!(table.set_column_size("b", 15.0));
    assert!(table.set_column_size("a", 50.0));
    assert!(table.set_column_size("a", 80.0));
    let window = table.window(WindowRequest {
        viewport: [10.0, 0.0],
        scroll: [95.0, 0.0],
        ..WindowRequest::default()
    });
    assert_eq!(column_keys(&window), ["c"]);
    assert_eq!(window.columns[0].x, 0.0);
}

#[test]
fn sticky_groups_push_off_and_scroll_end_follows_growth_and_resize() {
    let dataset = |more| {
        let mut rows: Vec<_> = ["a0", "a1", "a2", "b0", "b1"]
            .into_iter()
            .map(|key| record(key, &[("group", text(&key[..1]))]))
            .collect();
        if more {
            rows.push(record("b2", &[("group", text("b"))]));
        }
        rows
    };
    let mut table = Table::default();
    table.set_row_height(10.25);
    table.set_rows(dataset(false)).unwrap();
    table.set_group_by(Some("group".into()));
    let pins: [RowKey; 3] = ["a0".into(), "a0".into(), "missing".into()];
    let request = WindowRequest {
        viewport: [100.0, 20.5],
        scroll: [0.0, 35.875],
        sticky_groups: true,
        pinned_rows: &pins,
        ..WindowRequest::default()
    };
    let window = table.window(request);
    let sticky = window.rows.iter().find(|row| row.sticky).unwrap();
    assert_eq!(sticky.row.key, group("a"));
    assert_eq!(sticky.y, -5.125);
    assert!(sticky.visible);
    let offscreen: Vec<_> = window.rows.iter().filter(|row| !row.visible).collect();
    assert_eq!(offscreen.len(), 1);
    assert_eq!(offscreen[0].row.key, TableRowKey::Data("a0".into()));

    let at_end = WindowRequest {
        scroll: [0.0, 51.25],
        row_anchor: ScrollAnchor::End,
        ..request
    };
    assert_eq!(table.window(at_end).scroll[1], 51.25);
    table.set_rows(dataset(true)).unwrap();
    let grown = table.window(at_end);
    assert_eq!((grown.scroll[1], grown.scroll_delta[1]), (61.5, 10.25));
    table.set_row_height(24.5);
    let resized = table.window(WindowRequest {
        scroll: grown.scroll,
        ..at_end
    });
    assert_eq!((resized.scroll[1], resized.scroll_delta[1]), (175.5, 114.0));
}

fn numbered_row(index: usize) -> TableRowKey {
    TableRowKey::Data(index.to_string().into())
}

fn prefix(rows: &[(TableRowKey, f64)], end: usize) -> f64 {
    rows.iter().take(end).map(|(_, height)| height).sum()
}

fn assert_naive_window(
    window: &TableWindow,
    rows: &[(TableRowKey, f64)],
    target: f64,
    sticky: Option<(usize, f64)>,
) {
    let total = prefix(rows, rows.len());
    let offset = target.clamp(0.0, (total - window.viewport[1]).max(0.0));
    assert_eq!(window.row_count(), rows.len());
    assert_eq!(window.content_size[1], total);
    assert_eq!(window.scroll[1], offset);
    assert_eq!(
        window
            .rows
            .iter()
            .find(|row| row.sticky)
            .map(|row| (row.index, row.y)),
        sticky,
    );
    for row in &window.rows {
        let (key, height) = &rows[row.index];
        assert_eq!((&row.row.key, row.height), (key, *height));
        if !row.sticky {
            assert_eq!(row.y, prefix(rows, row.index) - offset);
        }
    }
    let inset = sticky.map_or(0.0, |(index, y)| (y + rows[index].1).max(0.0));
    let first = rows
        .iter()
        .enumerate()
        .scan(0.0, |start, (index, (_, height))| {
            let end = *start + height;
            let intersects = *start < offset + window.viewport[1] && end > offset + inset;
            *start = end;
            Some((index, intersects))
        })
        .find(|&(index, intersects)| {
            intersects && sticky.is_none_or(|(sticky, _)| index != sticky)
        });
    assert_eq!(
        window
            .rows
            .iter()
            .find(|row| !row.sticky && row.y + row.height > inset && row.y < window.viewport[1])
            .map(|row| row.index),
        first.map(|(index, _)| index),
    );
}

#[test]
fn keyed_row_updates_match_a_naive_prefix_sum_at_10k_and_100k() {
    for count in [10_000_usize, 100_000] {
        let anchor = count / 2;
        let prepended = count + 1;
        let make_row = |index: usize| {
            let mut row = record(&index.to_string(), &[("rank", UiValue::U64(index as u64))]);
            if index == count {
                row.parent = Some("2".into());
            }
            row
        };
        let mut table = Table::default();
        table.set_row_height(20.0);
        table.set_rows((0..=count).map(make_row).collect()).unwrap();
        assert!(table.resize_row(&anchor.to_string(), Some(36.5)));
        assert!(table.resize_row(&(anchor - 1).to_string(), Some(34.0)));
        assert!(table.resize_row(&count.to_string(), Some(18.25)));
        let band = |index| {
            (
                numbered_row(index),
                match index {
                    i if i == anchor => 36.5,
                    i if i == anchor - 1 => 34.0,
                    i if i == count => 18.25,
                    i if i == prepended => 31.5,
                    _ => 20.0,
                },
            )
        };
        let mut naive: Vec<_> = (0..count).map(band).collect();
        let u = 15.25;
        let initial = prefix(&naive, anchor) + u;
        let mut request = WindowRequest {
            viewport: [100.0, 49.0],
            scroll: [0.0, initial],
            overscan: [0, 2],
            ..Default::default()
        };
        assert_naive_window(&table.window(request), &naive, initial, None);

        table
            .set_rows(
                std::iter::once(prepended)
                    .chain(0..=count)
                    .map(make_row)
                    .collect(),
            )
            .unwrap();
        assert!(table.resize_row(&prepended.to_string(), Some(31.5)));
        naive.insert(0, band(prepended));
        let prepended_offset = prefix(&naive, anchor + 1) + u;
        let window = table.window(request);
        assert_naive_window(&window, &naive, prepended_offset, None);
        request.scroll = window.scroll;

        assert!(table.set_expanded(numbered_row(2), true));
        naive.insert(4, band(count));
        let expanded = prefix(&naive, anchor + 2) + u;
        let window = table.window(request);
        assert_naive_window(&window, &naive, expanded, None);
        request.scroll = window.scroll;

        table.set_sort(vec![SortColumn {
            column: "rank".into(),
            direction: SortDirection::Descending,
        }]);
        let _ = table.row_order();
        naive = std::iter::once(prepended)
            .chain((2..count).rev())
            .chain([count, 1, 0])
            .map(band)
            .collect();
        let anchor_index = count - anchor;
        let sorted = prefix(&naive, anchor_index) + u;
        let window = table.window(request);
        assert_naive_window(&window, &naive, sorted, None);
        request.scroll = window.scroll;

        table.set_filters(vec![Filter::Custom {
            column: None,
            predicate: RowPredicate::new(move |row| {
                row.cell("rank") != Some(&UiValue::U64(anchor as u64))
            }),
        }]);
        naive.remove(anchor_index);
        let filtered = prefix(&naive, anchor_index) + u;
        let window = table.window(request);
        assert_naive_window(&window, &naive, filtered, None);
        assert_eq!(naive[anchor_index].0, numbered_row(anchor - 1));
        request.scroll = window.scroll;

        assert!(table.resize_row(&(anchor - 1).to_string(), Some(9.0)));
        naive[anchor_index].1 = 9.0;
        let shrunk = prefix(&naive, anchor_index + 1).next_down();
        let window = table.window(request);
        assert_naive_window(&window, &naive, shrunk, None);
        assert_eq!(
            window.rows.iter().find(|row| row.visible).unwrap().row.key,
            numbered_row(anchor - 1)
        );
        request.scroll = window.scroll;

        assert!(table.resize_row(&prepended.to_string(), Some(88.75)));
        naive[0].1 = 88.75;
        let user_offset = request.scroll[1] + 0.03125;
        request.scroll[1] = user_offset;
        assert_naive_window(&table.window(request), &naive, user_offset, None);
        assert!(table.resize_row(&prepended.to_string(), Some(57.25)));
        naive[0].1 = 57.25;
        assert_naive_window(&table.window_at(request), &naive, user_offset, None);
    }
}

#[test]
fn sticky_push_off_preserves_the_first_scrollable_band_at_10k_and_100k() {
    for count in [10_000_usize, 100_000] {
        let split = count / 2;
        let mut table = Table::default();
        table.set_row_height(20.0);
        table
            .set_rows(
                (0..count)
                    .map(|index| {
                        record(
                            &index.to_string(),
                            &[("group", text(if index < split { "a" } else { "b" }))],
                        )
                    })
                    .collect(),
            )
            .unwrap();
        table.set_group_by(Some("group".into()));
        let mut naive: Vec<_> = (0..count)
            .map(|index| (numbered_row(index), 20.0))
            .collect();
        naive.insert(0, (group("a"), 20.0));
        let next_header = split + 1;
        naive.insert(next_header, (group("b"), 20.0));
        let inset = 7.25;
        let initial = prefix(&naive, next_header) - inset;
        let request = WindowRequest {
            viewport: [100.0, 64.0],
            scroll: [0.0, initial],
            sticky_groups: true,
            ..Default::default()
        };
        assert_naive_window(
            &table.window(request),
            &naive,
            initial,
            Some((0, inset - 20.0)),
        );
        assert!(table.resize_row(&(split - 1).to_string(), Some(36.0)));
        naive[split].1 = 36.0;
        let pushed = prefix(&naive, next_header) - inset;
        assert_naive_window(
            &table.window(request),
            &naive,
            pushed,
            Some((0, inset - 20.0)),
        );

        let body_offset = prefix(&naive, next_header + 1) + 2.5;
        let request = WindowRequest {
            scroll: [0.0, body_offset],
            ..request
        };
        assert_naive_window(
            &table.window_at(request),
            &naive,
            body_offset,
            Some((next_header, 0.0)),
        );
        assert!(table.resize_row(&split.to_string(), Some(31.5)));
        naive[next_header + 1].1 = 31.5;
        let resized = prefix(&naive, next_header + 2) + 2.5 - 20.0;
        assert_naive_window(
            &table.window(request),
            &naive,
            resized,
            Some((next_header, 0.0)),
        );
    }
}

#[test]
fn row_and_cell_selection_follow_keys_in_current_display_order() {
    let mut left = ColumnDef::new("b:c", 40.0);
    left.pin = ColumnPin::Left;
    let mut table = Table::new(vec![ColumnDef::new("c", 40.0), left]).unwrap();
    table
        .set_rows(vec![Row::new("a:b"), Row::new("a"), Row::new("末尾")])
        .unwrap();
    assert!(table.select_row("a:b", false, false));
    assert!(table.select_row("a", true, true));
    assert_eq!(table.row_selection().len(), 1);
    assert!(table.row_selection().contains("a"));
    table.set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    assert!(table.select_row("a:b", false, false));
    assert!(table.select_row("末尾", true, false));
    assert_eq!(table.row_selection().len(), 3);
    assert!(table.select_row("a", false, true));
    assert!(!table.row_selection().contains("a"));

    assert!(table.select_cell("a:b", "c", false, false));
    assert!(!table.cell_selected("a", "b:c"));
    assert!(table.select_cell("a", "b:c", true, false));
    assert_eq!(
        table.selected_cells().collect::<HashSet<_>>(),
        HashSet::from([("a:b", "b:c"), ("a:b", "c"), ("a", "b:c"), ("a", "c"),])
    );
    assert!(table.set_column_visible("c", false));
    table
        .set_rows(vec![Row::new("末尾"), Row::new("a"), Row::new("a:b")])
        .unwrap();
    assert!(table.cell_selected("a:b", "c"));
    assert!(table.row_selection().contains("末尾"));
    assert!(!table.select_cell("a:b", "c", false, false));
    assert!(table.select_cell("a", "b:c", false, true));
    assert!(!table.cell_selected("a", "b:c"));
}

#[test]
fn replacing_data_prunes_deleted_keys_from_selection() {
    let kept = ColumnDef::new("kept", 40.0);
    let removed = ColumnDef::new("removed", 40.0);
    let mut table = Table::new(vec![kept.clone(), removed.clone()]).unwrap();
    table
        .set_rows(vec![Row::new("stay"), Row::new("gone")])
        .unwrap();
    table.set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    assert!(table.select_row("stay", false, false));
    assert!(table.select_row("gone", false, true));
    assert!(table.select_cell("stay", "kept", false, false));
    assert!(table.select_cell("stay", "removed", false, true));
    assert!(table.select_cell("gone", "kept", false, true));

    assert!(table.set_column_visible("kept", false));
    table.set_rows(vec![Row::new("stay")]).unwrap();
    assert_eq!(table.row_selection().len(), 1);
    assert!(table.row_selection().contains("stay"));
    assert_eq!(
        table
            .row_selection()
            .cursor(SeatId::PRIMARY)
            .and_then(|cursor| cursor.anchor.as_deref()),
        Some("stay")
    );
    assert_eq!(
        table.selected_cells().collect::<HashSet<_>>(),
        HashSet::from([("stay", "kept"), ("stay", "removed")])
    );

    table
        .set_columns(vec![ColumnDef {
            visible: false,
            ..kept.clone()
        }])
        .unwrap();
    assert_eq!(
        table.selected_cells().collect::<Vec<_>>(),
        [("stay", "kept")]
    );

    table.set_columns(vec![kept, removed]).unwrap();
    table
        .set_rows(vec![Row::new("stay"), Row::new("gone")])
        .unwrap();
    assert!(!table.row_selection().contains("gone"));
    assert!(!table.cell_selected("gone", "kept"));
    assert!(!table.cell_selected("stay", "removed"));
}

#[test]
fn a_deleted_anchor_reanchors_to_the_nearest_projected_neighbor() {
    let mut table = Table::default();
    table.set_selection_mode(SelectionMode::Multiple, SelectionMode::Single);
    table
        .set_rows(["a", "deleted", "z", "last"].map(Row::new).into())
        .unwrap();
    assert!(table.select_row("deleted", false, false));
    assert!(table.select_row("last", true, false));
    assert!(!table.row_selection().contains("a"));
    table
        .set_rows(["last", "z", "a"].map(Row::new).into())
        .unwrap();
    assert!(table.select_row("last", true, false));
    assert_eq!(
        table
            .row_selection()
            .iter()
            .map(RowKey::as_str)
            .collect::<HashSet<_>>(),
        HashSet::from(["last", "z"])
    );
}

#[test]
fn header_groups_span_logical_leaves_across_virtual_windows_and_pin_regions() {
    let mut table = Table::new(
        ["left", "first", "second", "third", "loose", "right"]
            .map(|key| ColumnDef::new(key, 20.0))
            .into(),
    )
    .unwrap();
    assert!(table.set_column_pin("left", ColumnPin::Left));
    assert!(table.set_column_pin("right", ColumnPin::Right));
    let leaf = |key: &str| ColumnGroupChild::Leaf(key.into());
    let tools = ColumnGroup {
        key: "tools".into(),
        label: "Tools".into(),
        children: vec![
            leaf("left"),
            ColumnGroupChild::Group(ColumnGroup {
                key: "metrics".into(),
                label: "Metrics".into(),
                children: vec![leaf("first"), leaf("second")],
            }),
            leaf("third"),
            leaf("right"),
        ],
    };
    table.set_column_groups(vec![tools.clone()]).unwrap();
    let request = WindowRequest {
        viewport: [62.0, 10.0],
        scroll: [32.0, 0.0],
        ..Default::default()
    };
    let narrow = table.window(request);
    assert_eq!(column_keys(&narrow), ["left", "second", "third", "right"]);
    assert_eq!(narrow.header_groups.len(), 3);
    let coverage = |depth: usize| {
        narrow.header_groups[depth]
            .cells
            .iter()
            .map(|cell: &fret_table::HeaderCell| {
                (
                    cell.pin,
                    cell.first_column,
                    cell.col_span,
                    cell.row_span,
                    cell.x,
                    cell.width,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        coverage(0),
        [
            (ColumnPin::Left, 0, 1, 1, 0.0, 20.0),
            (ColumnPin::None, 1, 3, 1, -12.0, 60.0),
            (ColumnPin::Right, 5, 1, 1, 42.0, 20.0),
        ]
    );
    let metrics = &narrow.header_groups[1].cells[1];
    assert!(matches!(&metrics.kind, HeaderKind::Group { key, .. } if key == "metrics"));
    assert_eq!((metrics.first_column, metrics.col_span), (1, 2));
    assert_eq!(
        narrow.header_groups[2]
            .cells
            .iter()
            .map(|cell| &cell.kind)
            .collect::<Vec<_>>(),
        [
            &HeaderKind::Placeholder("left".into()),
            &HeaderKind::Leaf("second".into()),
            &HeaderKind::Placeholder("third".into()),
            &HeaderKind::Placeholder("right".into()),
        ]
    );
    let wide = table.window(WindowRequest {
        viewport: [140.0, 10.0],
        ..Default::default()
    });
    let loose = wide.header_groups[0]
        .cells
        .iter()
        .find(|cell| cell.kind == HeaderKind::Leaf("loose".into()))
        .unwrap();
    assert_eq!((loose.col_span, loose.row_span), (1, 3));
    assert_eq!(
        table.set_column_groups(vec![tools.clone(), tools]),
        Err(TableError::DuplicateColumnGroup("tools".into()))
    );
    assert_eq!(table.window(request).header_groups, narrow.header_groups);
    assert!(table.move_column("loose", 2));
    let order = table.column_state();
    table.restore_column_state(&order).unwrap();
    let split = table.window(WindowRequest {
        viewport: [140.0, 10.0],
        ..Default::default()
    });
    assert_eq!(
        split.header_groups[0]
            .cells
            .iter()
            .filter(
                |cell| cell.pin == ColumnPin::None && matches!(cell.kind, HeaderKind::Group { .. })
            )
            .map(|cell| (cell.first_column, cell.col_span))
            .collect::<Vec<_>>(),
        [(1, 1), (3, 2)]
    );
    assert!(table.set_column_visible("first", false));
    assert!(table.set_column_pin("second", ColumnPin::Right));
    let pinned = table.window(WindowRequest {
        viewport: [140.0, 10.0],
        ..Default::default()
    });
    let metrics = pinned.header_groups[1]
        .cells
        .iter()
        .find(|cell| matches!(&cell.kind, HeaderKind::Group { key, .. } if key == "metrics"))
        .unwrap();
    assert_eq!((metrics.pin, metrics.col_span), (ColumnPin::Right, 1));
}

#[test]
fn composable_filters_feed_facets_and_collapsed_group_and_footer_aggregates() {
    let mut table = Table::new(
        ["group", "label", "score", "tag"]
            .map(|key| ColumnDef::new(key, 50.0))
            .into(),
    )
    .unwrap();
    let make = |key, bucket, label, score, tag, amount, mean| {
        record(
            key,
            &[
                ("group", text(bucket)),
                ("label", text(label)),
                ("score", score),
                ("tag", text(tag)),
                ("amount", UiValue::I64(amount)),
                ("mean", UiValue::F64(mean)),
                ("high", UiValue::I64(amount)),
            ],
        )
    };
    let mut child = make("child", "west", "Éclair", UiValue::I64(3), "blue", 2, 2.0);
    child.parent = Some("parent".into());
    table
        .set_rows(vec![
            make(
                "parent",
                "east",
                "Ancestor",
                UiValue::I64(99),
                "blue",
                100,
                100.0,
            ),
            child,
            make("east", "east", "ÉCLAIR", UiValue::F64(7.0), "green", 4, 4.0),
            make("west", "west", "éclair", UiValue::I64(3), "blue", 6, 6.0),
            make(
                "over",
                "west",
                "éclair",
                UiValue::U64(9_007_199_254_740_993),
                "green",
                90,
                90.0,
            ),
            make(
                "missing",
                "west",
                "éclair",
                UiValue::Null,
                "green",
                90,
                90.0,
            ),
            make(
                "other-tag",
                "west",
                "éclair",
                UiValue::I64(5),
                "red",
                90,
                90.0,
            ),
            make(
                "blocked",
                "east",
                "éclair",
                UiValue::I64(6),
                "blue",
                90,
                90.0,
            ),
        ])
        .unwrap();
    table.set_filters(vec![
        Filter::ContainsInsensitive {
            column: "label".into(),
            text: "ÉcL".into(),
        },
        Filter::NumberRange {
            column: "score".into(),
            min: Some(3.0),
            max: Some(7.0),
        },
        Filter::OneOf {
            column: "tag".into(),
            values: HashSet::from([text("blue"), text("green")]),
        },
        Filter::Custom {
            column: None,
            predicate: RowPredicate::new(|row| row.key != "blocked"),
        },
    ]);
    table.set_group_by(Some("group".into()));
    assert!(table.set_expanded(group("east"), false));
    assert_eq!(data_keys(&mut table), ["west"]);
    let facet = table.column_facets("score").unwrap();
    assert_eq!(
        facet.unique_counts,
        [
            (UiValue::I64(3), 2),
            (UiValue::F64(7.0), 1),
            (UiValue::U64(9_007_199_254_740_993), 1),
            (UiValue::Null, 1),
        ]
    );
    assert_eq!(
        facet.min_max,
        Some([UiValue::I64(3), UiValue::U64(9_007_199_254_740_993)])
    );
    let specs = [
        ("amount".into(), Aggregation::Sum),
        ("mean".into(), Aggregation::Avg),
        ("score".into(), Aggregation::Min),
        ("high".into(), Aggregation::Max),
        ("tag".into(), Aggregation::Count),
    ]
    .into();
    let east = table.group_aggregates(&group("east"), &specs).unwrap();
    assert_eq!(east["amount"], UiValue::F64(6.0));
    assert_eq!(east["mean"], UiValue::F64(3.0));
    assert_eq!(east["tag"], UiValue::U64(2));
    assert!(table.group_aggregates(&group("missing"), &specs).is_none());
    let footer = table.footer_aggregates(&specs);
    assert_eq!(footer["amount"], UiValue::F64(12.0));
    assert_eq!(footer["mean"], UiValue::F64(4.0));
    assert_eq!(footer["score"], UiValue::I64(3));
    assert_eq!(footer["high"], UiValue::I64(6));
    assert_eq!(footer["tag"], UiValue::U64(3));
}

#[test]
fn marquee_respects_the_pinned_gutter_and_retracts_only_its_own_contribution() {
    let mut table = Table::new(
        ["left", "a", "b", "right"]
            .map(|key| ColumnDef::new(key, 20.0))
            .into(),
    )
    .unwrap();
    table.set_column_pin("left", ColumnPin::Left);
    table.set_column_pin("right", ColumnPin::Right);
    table.set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    table.set_row_height(10.0);
    table
        .set_rows((0..16).map(|index| Row::new(index.to_string())).collect())
        .unwrap();
    assert!(table.resize_row("1", Some(15.0)));
    let window = table.window(WindowRequest {
        viewport: [140.0, 30.0],
        ..Default::default()
    });
    assert_eq!(window.content_point([105.0, 20.0]), [60.0, 20.0]);
    assert_eq!(window.content_point([125.0, 20.0]), [65.0, 20.0]);
    assert_eq!(
        window.marquee_scroll_direction([105.0, 30.0], 10.0),
        [0.0, 1.0]
    );
    let rect = |start, end| TableMarquee {
        target: MarqueeTarget::Cells,
        start,
        end,
    };
    assert!(table.select_cell("0", "left", false, false));
    let primary = SeatId::PRIMARY;
    let other = SeatId(9);
    assert!(table.preview_marquee(primary, rect([20.0, 25.0], [60.0, 105.0])));
    assert!(
        !window
            .rows
            .iter()
            .any(|row| row.row.key == TableRowKey::Data("9".into()))
    );
    assert!(table.cell_selected("9", "b"));
    assert!(!table.cell_selected("9", "right"));
    assert!(!table.cell_selected("1", "a"));
    assert!(table.preview_marquee(other, rect([40.0, 95.0], [60.0, 115.0])));
    assert!(table.preview_marquee(primary, rect([20.0, 25.0], [40.0, 10.0])));
    assert!(table.cell_selected("1", "a"));
    assert!(!table.cell_selected("2", "a"));
    assert!(table.cell_selected("9", "b"));
    table.cancel_marquee(primary, MarqueeTarget::Cells);
    table.finish_marquee(other, MarqueeTarget::Cells);
    table.cancel_marquee(other, MarqueeTarget::Cells);
    assert_eq!(
        table.selected_cells().collect::<HashSet<_>>(),
        HashSet::from([("0", "left"), ("9", "b"), ("10", "b")])
    );
    assert!(table.select_marquee(
        rect([23.0, 0.0], window.content_point([102.0, 10.0])),
        false
    ));
    assert_eq!(
        table.selected_cells().collect::<HashSet<_>>(),
        HashSet::from([("0", "a"), ("0", "b")])
    );
}
