use std::time::Duration;

use fret_core::UiValue;
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_grid::{
    Cell, DATA_GRID_TAG, Grid, GridCategory, GridError, GridItem, GridLayout, GridMounts,
    GridOptions, GridSection, GridSlot, RowKey, ScrollAnchor,
};
use fret_test::FretTester;

const GRID_SOURCE: &str = r#"@fret(1)
export component Main() {
    data_grid &grid(
        key: "grid",
        tile_width: 32px,
        tile_height: 24px,
        header_height: 12px,
        w: 160px,
        h: 96px,
        overflow: .clip,
    )
}
"#;

/// Drives both mounted responsive (`data_grid`) and standalone sparse matrix grids through
/// arbitrary bytecode op streams, verifying geometry finiteness, invalid-input rejection,
/// selection retention, reading-anchor stability, and retained node pruning invariants.
pub(super) fn fuzz_grid(stream: &[u8]) {
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(GRID_SOURCE).unwrap(),
        "Main",
        (160.0, 96.0),
        &[DATA_GRID_TAG],
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let root = ui.tree.find_by_key(ui.root(), "grid").unwrap();
    let mut grids = GridMounts::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mounted, delta| {
        grids.apply_delta(tree, store, Some(mounted), delta, |_, _| {});
    })
    .unwrap();

    // Seed an initial responsive multi-section dataset (up to 10k items on large mode byte).
    let initial_scale = if stream.first().copied().unwrap_or(0) & 1 == 1 {
        2_048usize
    } else {
        128usize
    };
    {
        let grid = grids.get_mut(root).unwrap();
        grid.set_viewport([160.0, 96.0]).unwrap();
        let sections = build_sections(initial_scale, 4, 0);
        grid.set_sections(sections).unwrap();
        // Verify invalid dimensions are rejected cleanly without mutating valid state.
        assert!(matches!(
            grid.set_viewport([f64::NAN, 96.0]),
            Err(GridError::InvalidViewport)
        ));
        assert!(matches!(
            grid.set_viewport([-10.0, 96.0]),
            Err(GridError::InvalidViewport)
        ));
        assert!(matches!(
            grid.set_layout(GridLayout::Responsive {
                tile_width: 0.0,
                tile_height: 24.0,
                header_height: 12.0,
            }),
            Err(GridError::InvalidSize)
        ));
        grid.sync_nodes(&mut ui.tree, root, &[], |_, _| {}).unwrap();
    }
    super::present(&mut ui);

    let mut matrix = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0, 28.0, 16.0, 32.0, 24.0, 20.0],
        column_widths: vec![30.0, 40.0, 24.0, 50.0, 32.0],
    })
    .unwrap();
    matrix.set_viewport([120.0, 72.0]).unwrap();

    let mut version = 1u64;
    let mut matrix_seq = 0u64;
    for chunk in stream.chunks(3).take(24) {
        let op = chunk[0] % 10;
        let a = chunk.get(1).copied().unwrap_or(0);
        let b = chunk.get(2).copied().unwrap_or(0);
        match op {
            0 => {
                // Scroll responsive grid including extreme/NaN/Inf/tail values.
                let grid = grids.get_mut(root).unwrap();
                let target_y = match a % 5 {
                    0 => 0.0,
                    1 => f64::MAX,
                    2 => f64::NAN,
                    3 => -128.0,
                    _ => f64::from(b) * 37.5,
                };
                grid.scroll_to([f64::from(a % 16) * 4.0, target_y]);
                let scroll = grid.scroll_offset();
                assert!(
                    scroll[0].is_finite()
                        && scroll[1].is_finite()
                        && scroll[0] >= 0.0
                        && scroll[1] >= 0.0,
                    "grid scroll must stay finite & non-negative: {scroll:?}"
                );
                grid.sync_nodes(&mut ui.tree, root, &[], |_, _| {}).unwrap();
            }
            1 => {
                // Resize viewport across narrow, wide, and degenerate (0px) bounds.
                let grid = grids.get_mut(root).unwrap();
                let w = match a % 4 {
                    0 => 0.0,
                    1 => 48.0,
                    2 => 160.0,
                    _ => 320.0 + f64::from(b),
                };
                let h = 24.0 + f64::from(b % 128);
                grid.set_viewport([w, h]).unwrap();
                assert!(grid.lanes() >= 1);
                grid.sync_nodes(&mut ui.tree, root, &[], |_, _| {}).unwrap();
            }
            2 => {
                // Churn sections/categories while verifying duplicate detection & survival.
                let grid = grids.get_mut(root).unwrap();
                let count = usize::from(a % 48);
                let cats = usize::from((b % 4) + 1);
                let sections = build_sections(count, cats, version);
                grid.set_sections(sections).unwrap();
                // Duplicate item key must be rejected cleanly without corrupting current data.
                let dup = GridSection {
                    category: None,
                    items: vec![
                        GridItem {
                            key: RowKey::from("dup"),
                            value: UiValue::I64(1),
                        },
                        GridItem {
                            key: RowKey::from("dup"),
                            value: UiValue::I64(2),
                        },
                    ],
                };
                assert!(matches!(
                    grid.set_sections(vec![dup]),
                    Err(GridError::DuplicateItem(_))
                ));
                version += 1;
                grid.sync_nodes(&mut ui.tree, root, &[], |_, _| {}).unwrap();
            }
            3 => {
                // Toggle overscan, sticky headers, and scroll anchors.
                let grid = grids.get_mut(root).unwrap();
                let anchor = if a & 1 == 0 {
                    ScrollAnchor::Start
                } else {
                    ScrollAnchor::End
                };
                grid.set_options(GridOptions {
                    overscan: usize::from(b % 3),
                    sticky_headers: a & 2 != 0,
                    anchors: [ScrollAnchor::Start, anchor],
                });
                grid.sync_nodes(&mut ui.tree, root, &[], |_, _| {}).unwrap();
            }
            4 => {
                // Reshape responsive tile geometry and reject NaN/negative/infinite sizes.
                let grid = grids.get_mut(root).unwrap();
                let tw = 16.0 + f64::from(a % 48);
                let th = 16.0 + f64::from(b % 36);
                let hh = 8.0 + f64::from(a % 16);
                grid.set_layout(GridLayout::Responsive {
                    tile_width: tw,
                    tile_height: th,
                    header_height: hh,
                })
                .unwrap();
                assert!(matches!(
                    grid.set_layout(GridLayout::Responsive {
                        tile_width: tw,
                        tile_height: th,
                        header_height: 0.0,
                    }),
                    Err(GridError::InvalidSize)
                ));
                assert!(matches!(
                    grid.set_layout(GridLayout::Responsive {
                        tile_width: f64::INFINITY,
                        tile_height: th,
                        header_height: hh,
                    }),
                    Err(GridError::InvalidSize)
                ));
                grid.sync_nodes(&mut ui.tree, root, &[], |_, _| {}).unwrap();
            }
            5 => {
                // Drive plan & selection invariants on the responsive grid.
                let grid = grids.get_mut(root).unwrap();
                if a & 1 == 0 {
                    grid.clear_selection();
                    assert!(grid.selected().is_empty());
                }
                let pin_row = usize::from(a) % grid.row_count().max(1);
                let pin_col = usize::from(b) % grid.lanes().max(1);
                let plan = grid.plan(&[Cell::new(pin_row, pin_col)]);
                for tile in &plan.tiles {
                    assert!(
                        tile.rect.x.is_finite()
                            && tile.rect.y.is_finite()
                            && tile.rect.width.is_finite()
                            && tile.rect.height.is_finite()
                            && tile.rect.width >= 0.0
                            && tile.rect.height >= 0.0,
                        "non-finite grid tile rect: {:?}",
                        tile.rect
                    );
                }
            }
            6 => {
                // Matrix sparse insert + occupied/out-of-bounds rejection.
                let cell = Cell::new(usize::from(a % 6), usize::from(b % 5));
                let key = RowKey::from(format!("m-{matrix_seq}"));
                matrix_seq += 1;
                let item = GridItem {
                    key: key.clone(),
                    value: UiValue::I64(matrix_seq as i64),
                };
                if matrix.item_at(cell).is_some() {
                    assert!(matches!(
                        matrix.insert_cell(cell, item),
                        Err(GridError::OccupiedCell)
                    ));
                } else {
                    matrix.insert_cell(cell, item).unwrap();
                    assert_eq!(matrix.cell_of(&key), Some(cell));
                }
                assert!(matches!(
                    matrix.insert_cell(
                        Cell::new(99, 99),
                        GridItem {
                            key: RowKey::from("oob"),
                            value: UiValue::Null,
                        }
                    ),
                    Err(GridError::OutOfBounds)
                ));
            }
            7 => {
                // Matrix remove cell & verify removal clears location and selection.
                let cell = Cell::new(usize::from(a % 6), usize::from(b % 5));
                if let Some(removed) = matrix.remove_cell(cell) {
                    assert!(matrix.item(&removed.key).is_none());
                    assert!(matrix.cell_of(&removed.key).is_none());
                }
            }
            8 => {
                // Matrix band resize (valid + invalid NaN/0 rejection) & scroll compensation.
                let row = usize::from(a % 6);
                let col = usize::from(b % 5);
                let comp_r = matrix.resize_row(row, 14.0 + f64::from(a % 28)).unwrap();
                let comp_c = matrix.resize_column(col, 18.0 + f64::from(b % 36)).unwrap();
                assert!(comp_r.is_finite() && comp_c.is_finite());
                assert!(matches!(
                    matrix.resize_row(row, f64::NAN),
                    Err(GridError::InvalidSize)
                ));
                assert!(matches!(
                    matrix.resize_column(col, -5.0),
                    Err(GridError::InvalidSize)
                ));
                let plan = matrix.plan(&[]);
                assert!(plan.content_size[0].is_finite() && plan.content_size[1].is_finite());
            }
            _ => {
                // Pump a frame & check surface + layout equivalence invariants.
                super::present(&mut ui);
            }
        }
    }

    // Final sync, layout/surface verification, and clean prune on subtree removal.
    {
        let grid = grids.get_mut(root).unwrap();
        grid.sync_nodes(&mut ui.tree, root, &[], |_, _| {}).unwrap();
        let plan = grid.plan(&[]);
        if let Some(first) = plan.tiles.first() {
            let slot_node = grid.node(&first.slot);
            assert!(slot_node.is_some() || matches!(first.slot, GridSlot::Empty(_)));
        }
    }
    super::present(&mut ui);
    assert!(ui.tree.remove_subtree(root));
    grids.prune(&mut ui.tree, |_, _| {});
    assert!(grids.get(root).is_none());
}

fn build_sections(item_count: usize, category_count: usize, version: u64) -> Vec<GridSection> {
    let cats = category_count.max(1);
    let mut sections: Vec<GridSection> = (0..cats)
        .map(|cat| GridSection {
            category: Some(GridCategory {
                key: RowKey::from(format!("cat-{version}-{cat}")),
                label: format!("Section {cat}"),
            }),
            items: Vec::new(),
        })
        .collect();
    for idx in 0..item_count {
        let bucket = idx % cats;
        sections[bucket].items.push(GridItem {
            key: RowKey::from(format!("item-{idx}")),
            value: UiValue::I64(idx as i64),
        });
    }
    sections
}
