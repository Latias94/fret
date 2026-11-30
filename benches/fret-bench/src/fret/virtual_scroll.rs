use std::ops::Range;

use fret_bench::{B4_X_STEP, B4_Y_STEP, Report, measure, sample, scroll_offset};
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    layout::{EdgeInsets, Length, Position, Size, ViewportMetrics, layout_tree},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{Color, DrawList};
use fret_widgets::virtual_list::{
    NodePool, PoolChange, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis,
};

use super::gpu::ScrollTarget;

const ROWS: usize = 100_000;
const MIN_ROW_HEIGHT: usize = 16;
const WIDTH: usize = 960;
const HEIGHT: usize = 768;
const OVERSCAN: usize = 2;

struct VirtualView {
    tree: UiTree,
    root: NodeId,
    pool: NodePool<(usize, usize)>,
    columns: VirtualAxis,
    column_count: usize,
    column_width: usize,
    text: TextLayoutCache,
    paint_cache: PaintCache,
    list: DrawList,
}

impl VirtualView {
    fn new(column_count: usize, column_width: usize) -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(WIDTH as f32);
                style.height = Length::Px(HEIGHT as f32);
                style.clip_children = true;
            }),
        );
        Self {
            tree,
            root,
            pool: NodePool::default(),
            columns: VirtualAxis::new(column_count, 1, SizeModel::Uniform(column_width as f64))
                .expect("virtual columns"),
            column_count,
            column_width,
            text: TextLayoutCache::new(),
            paint_cache: PaintCache::new(),
            list: DrawList::new(),
        }
    }

    fn scroll(&mut self, rows: &VirtualAxis, x: f64, y: f64) -> usize {
        let (row_window, top) = window(rows, ROWS, HEIGHT, MIN_ROW_HEIGHT, y);
        let (column_window, left) = window(
            &self.columns,
            self.column_count,
            WIDTH,
            self.column_width,
            x,
        );
        let keys = || {
            row_window
                .clone()
                .flat_map(|row| column_window.clone().map(move |column| (row, column)))
        };
        let root = self.root;
        let mut spawned = 0;
        self.pool.reconcile(&mut self.tree, keys(), |tree, change| {
            if let PoolChange::Bind {
                node,
                previous: None,
                ..
            } = change
            {
                tree.append_child(root, node).expect("pooled cell parent");
                spawned += 1;
            }
        });
        for (row, column) in keys() {
            let node = self.pool.get(&(row, column)).expect("planned cell");
            let row_top = rows.prefix(row);
            let column_left = self.columns.prefix(column);
            let shade = if (row + column).is_multiple_of(2) {
                0.1
            } else {
                0.2
            };
            self.tree
                .set_style(
                    node,
                    NodeStyle::default().with(|style| {
                        style.position = Position::Absolute;
                        style.width = Length::Px(self.column_width as f32);
                        style.height = Length::Px((rows.prefix(row + 1) - row_top) as f32);
                        style.inset = EdgeInsets {
                            start: Length::Px((column_left - left) as f32),
                            top: Length::Px((row_top - top) as f32),
                            ..EdgeInsets::default()
                        };
                        style.background = Color::from_linear(shade, 0.25, 0.35, 1.0);
                    }),
                )
                .expect("pooled cell geometry");
        }
        layout_tree(
            &mut self.tree,
            ViewportMetrics::new((WIDTH as f32, HEIGHT as f32)),
            |_, _, _, _, _| Size::ZERO,
        );
        extract_draw_list(
            &self.tree,
            self.root,
            &mut self.text,
            &mut self.paint_cache,
            1.0,
            &mut self.list,
        );
        self.tree.clear_dirty();
        spawned
    }

    fn check_pool(&self, frame: usize, spawned: usize) {
        let rows = slots(ROWS, HEIGHT, MIN_ROW_HEIGHT);
        let columns = slots(self.column_count, WIDTH, self.column_width);
        assert_eq!(self.pool.len(), rows * columns);
        assert_eq!(self.tree.children(self.root).len(), rows * columns);
        assert_eq!(spawned, if frame == 0 { rows * columns } else { 0 });
    }
}

fn slots(items: usize, viewport: usize, shortest: usize) -> usize {
    items.min(viewport.div_ceil(shortest) + 1 + 2 * OVERSCAN)
}

fn window(
    axis: &VirtualAxis,
    items: usize,
    viewport: usize,
    shortest: usize,
    offset: f64,
) -> (Range<usize>, f64) {
    let frame = axis.begin_frame(offset, viewport as f64, ScrollAnchor::Start);
    let plan = axis.plan(&frame, OVERSCAN, &[], &[]);
    // Fill the pool to the maximum window size, including partial edge bands and overscan.
    let slots = slots(items, viewport, shortest);
    let start = plan.window.start.min(items - slots);
    debug_assert!(plan.window.end <= start + slots);
    (start..start + slots, plan.scroll_offset)
}

pub(super) fn run() -> Report {
    let heights = SegmentTree::new(
        (0..ROWS)
            .map(|row| (MIN_ROW_HEIGHT + row % 17) as f64)
            .collect(),
    )
    .expect("variable row heights");
    let rows = VirtualAxis::new(ROWS, 1, SizeModel::Variable(heights)).expect("virtual row axis");
    let mut list = VirtualView::new(1, WIDTH);
    let mut grid = VirtualView::new(100, 96);
    let y_limit = rows.total_size() - HEIGHT as f64;
    let x_limit = grid.columns.total_size() - WIDTH as f64;
    let mut target = ScrollTarget::new(WIDTH as u32, HEIGHT as u32).ok();
    let scope = if target.is_some() {
        "Window planning, NodePool, layout, extraction, and completed wgpu offscreen frame for a 100,000-row list and a dual-axis grid"
    } else {
        "CPU window planning, NodePool, layout and draw extraction for a 100,000-row list and a dual-axis grid. No wgpu adapter available"
    };
    sample("B4", scope, |frame| {
        let x = scroll_offset(frame, B4_X_STEP, x_limit);
        let y = scroll_offset(frame, B4_Y_STEP, y_limit);
        let mut spawned = (0, 0);
        let measurement = measure(|| {
            spawned = (list.scroll(&rows, 0.0, y), grid.scroll(&rows, x, y));
            target
                .as_mut()
                .map(|target| target.render([&list.list, &grid.list]))
        });
        list.check_pool(frame, spawned.0);
        grid.check_pool(frame, spawned.1);
        measurement
    })
}
