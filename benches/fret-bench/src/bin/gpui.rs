//! GPUI CPU benchmarks using real layout and scene construction on its test platform.

use fret_bench::{
    B4_X_STEP, B4_Y_STEP, Report, measure, print_reports, sample, scroll_offset, wanted,
};
use gpui::{
    AnyView, AnyWindowHandle, Bounds, Entity, ListAlignment, ListState, Pixels, StyledText,
    TestAppContext, TextLayout, Window, WindowBounds, WindowHandle, WindowOptions, div, list,
    point, prelude::*, px, rgb, size,
};

const VIEWPORT_WIDTH: f32 = 960.0;
const VIEWPORT_HEIGHT: f32 = 768.0;
const TILE_SIDE: usize = 100;
const TILE_SIZE: f32 = 12.0;
const TILE_EXTENT: f32 = TILE_SIDE as f32 * TILE_SIZE;
const FILL: u32 = 0x284460;
const HIGHLIGHT: u32 = 0xcf4460;

fn main() {
    type Workload = (&'static str, fn() -> Report);
    let workloads: [Workload; 7] = [
        ("B1", || tile_grid(GridEdit::Fill)),
        ("B2", || tile_grid(GridEdit::Text)),
        ("B3", selection),
        ("B4", virtual_scroll),
        ("B5", resize),
        ("B6", || {
            Report::skip(
                "B6",
                "GPUI has no declarative reactive diamond DAG with an equality cutoff.",
            )
        }),
        ("B7", rebuild),
    ];
    let reports: Vec<_> = workloads
        .into_iter()
        .filter(|(id, _)| wanted(id))
        .map(|(_, run)| run())
        .collect();
    print_reports("GPUI", &reports);
}

fn test_window<V: Render + 'static>(
    width: f32,
    height: f32,
    build: impl FnOnce(&mut Context<V>) -> V,
) -> (TestAppContext, WindowHandle<V>) {
    let app = TestAppContext::single();
    let window = app
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: point(px(0.0), px(0.0)),
                        size: size(px(width), px(height)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |_, cx| cx.new(build),
            )
        })
        .expect("open a GPUI test window");
    // test-support draws dirty windows synchronously when an app update flushes effects.
    (app, window)
}

enum GridEdit {
    Fill,
    Text,
}

struct TileGrid {
    rows: Vec<AnyView>,
    edited: Entity<TileRow>,
}

impl Render for TileGrid {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(self.rows.iter().cloned())
    }
}

struct TileRow {
    highlight: bool,
    label: &'static str,
}

impl Render for TileRow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .text_size(px(8.0))
            .line_height(px(TILE_SIZE))
            .text_color(rgb(0xffffff))
            .children((0..TILE_SIDE).map(|column| {
                let fill = if self.highlight && column == TILE_SIDE - 1 {
                    HIGHLIGHT
                } else {
                    FILL
                };
                let tile = div().size(px(TILE_SIZE)).flex_shrink_0().bg(rgb(fill));
                if column.is_multiple_of(5) {
                    tile.overflow_hidden()
                        .child(if column == 0 { self.label } else { "A" })
                } else {
                    tile
                }
            }))
    }
}

fn tile_grid(edit: GridEdit) -> Report {
    let (id, scope, edited_row) = match edit {
        GridEdit::Fill => (
            "B1",
            "One tile fill change with GPUI row view caching, CPU layout and scene construction; mock text and no GPU submission.",
            TILE_SIDE - 1,
        ),
        GridEdit::Text => (
            "B2",
            "One clipped A/AA edit with GPUI row view caching, CPU layout and scene construction; mock text metrics, zero glyph raster bounds, and no GPU submission.",
            0,
        ),
    };
    let (mut app, window) = test_window(TILE_EXTENT, TILE_EXTENT, |cx| {
        let rows: Vec<_> = (0..TILE_SIDE)
            .map(|_| {
                cx.new(|_| TileRow {
                    highlight: false,
                    label: "A",
                })
            })
            .collect();
        let edited = rows[edited_row].clone();
        let style = div()
            .w(px(TILE_EXTENT))
            .h(px(TILE_SIZE))
            .flex_shrink_0()
            .style()
            .clone();
        TileGrid {
            rows: rows
                .into_iter()
                .map(|row| AnyView::from(row).cached(style.clone()))
                .collect(),
            edited,
        }
    });
    let edited = window
        .read_with(&app, |grid, _| grid.edited.clone())
        .expect("read the editable grid row");
    sample(id, scope, |frame| {
        measure(|| {
            edited.update(&mut app, |row, cx| {
                let alternate = frame.is_multiple_of(2);
                match edit {
                    GridEdit::Fill => row.highlight = alternate,
                    GridEdit::Text => row.label = if alternate { "AA" } else { "A" },
                }
                cx.notify();
            });
            None
        })
    })
}

struct Selection {
    row: usize,
}

impl Render for Selection {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .children((0..10_000).map(|row| {
                let fill = if row == self.row { HIGHLIGHT } else { FILL };
                div().w_full().h(px(20.0)).flex_shrink_0().bg(rgb(fill))
            }))
    }
}

fn selection() -> Report {
    let (mut app, window) = test_window(VIEWPORT_WIDTH, VIEWPORT_HEIGHT, |_| Selection { row: 0 });
    sample(
        "B3",
        "Move selection between two visible rows of a non-virtualized 10,000-row view; rebuild elements, lay out and record the CPU scene.",
        |frame| {
            measure(|| {
                window
                    .update(&mut app, |view, _, cx| {
                        view.row = usize::from(frame.is_multiple_of(2));
                        cx.notify();
                    })
                    .expect("move the GPUI row selection");
                None
            })
        },
    )
}

const VIRTUAL_ROWS: usize = 100_000;
const GRID_COLUMNS: usize = 100;
const COLUMN_WIDTH: f32 = 96.0;

struct VirtualRows {
    list: ListState,
    grid: ListState,
    left: f32,
}

impl VirtualRows {
    fn new() -> Self {
        Self {
            list: ListState::new(VIRTUAL_ROWS, ListAlignment::Top, px(64.0)),
            grid: ListState::new(VIRTUAL_ROWS, ListAlignment::Top, px(64.0)),
            left: 0.0,
        }
    }

    fn scroll(&mut self, frame: usize) {
        self.list.scroll_by(px(B4_Y_STEP as f32));
        self.grid.scroll_by(px(B4_Y_STEP as f32));
        let max_left = GRID_COLUMNS as f32 * COLUMN_WIDTH - VIEWPORT_WIDTH;
        self.left = scroll_offset(frame, B4_X_STEP, f64::from(max_left)) as f32;
    }
}

fn row_height(row: usize) -> Pixels {
    px(16.0 + (row % 17) as f32)
}

impl Render for VirtualRows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let left = self.left;
        let first_column = (left / COLUMN_WIDTH) as usize;
        let end_column = ((left + VIEWPORT_WIDTH) / COLUMN_WIDTH).ceil() as usize;
        let rows = list(self.list.clone(), |row, _, _| {
            let fill = if row.is_multiple_of(2) {
                FILL
            } else {
                HIGHLIGHT
            };
            div()
                .w_full()
                .h(row_height(row))
                .bg(rgb(fill))
                .into_any_element()
        });
        let grid = list(self.grid.clone(), move |row, _, _| {
            div()
                .w_full()
                .h(row_height(row))
                .children((first_column..end_column).map(|column| {
                    let fill = if (row + column).is_multiple_of(2) {
                        FILL
                    } else {
                        HIGHLIGHT
                    };
                    div()
                        .absolute()
                        .left(px(column as f32 * COLUMN_WIDTH - left))
                        .top(px(0.0))
                        .w(px(COLUMN_WIDTH))
                        .h_full()
                        .bg(rgb(fill))
                }))
                .into_any_element()
        });
        div()
            .size_full()
            .flex()
            .child(rows.w(px(VIEWPORT_WIDTH)).h_full().flex_shrink_0())
            .child(grid.w(px(VIEWPORT_WIDTH)).h_full().flex_shrink_0())
    }
}

fn virtual_scroll() -> Report {
    let (mut app, window) = test_window(2.0 * VIEWPORT_WIDTH, VIEWPORT_HEIGHT, |_| {
        VirtualRows::new()
    });
    sample(
        "B4",
        "Scroll a 100,000-row variable-height list and a 100,000 by 100 grid in 960 by 768 panes. GPUI ListState measures rows lazily and the grid culls columns explicitly. CPU layout and scene construction.",
        |frame| {
            measure(|| {
                window
                    .update(&mut app, |view, _, cx| {
                        view.scroll(frame);
                        cx.notify();
                    })
                    .expect("scroll the GPUI list and grid");
                None
            })
        },
    )
}

#[derive(Default)]
struct NestedLayout {
    first_text: Option<TextLayout>,
}

impl Render for NestedLayout {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // One root, one top-level grid, and 83 cards of six elements each.
        let cards = div()
            .grid()
            .grid_cols(5)
            .gap(px(2.0))
            .children((0..83).map(|card| {
                div().flex().flex_col().min_w_0().child(
                    div()
                        .grid()
                        .grid_cols(2)
                        .gap(px(2.0))
                        .children((0..4).map(|label| {
                            let text = StyledText::new("AAAAA AAAAAA");
                            if card == 0 && label == 0 {
                                self.first_text = Some(text.layout().clone());
                            }
                            text
                        })),
                )
            }));
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            // The mock label measures 95.76 px, between the two column widths.
            .text_size(px(13.3))
            .line_height(px(10.0))
            .child(cards)
    }
}

fn resize() -> Report {
    use fret_bench::B5_WIDTHS;

    let (app, window) = test_window(B5_WIDTHS[1] as f32, VIEWPORT_HEIGHT, |_| {
        NestedLayout::default()
    });
    sample(
        "B5",
        "Simulated 960/992 by 768 resize through the GPUI window callback; 500 nested Flex/Grid nodes and mock-metric wrapped text. CPU layout and scene construction.",
        |frame| {
            let width = B5_WIDTHS[frame % 2] as f32;
            let narrow = width == B5_WIDTHS[0] as f32;
            let measurement = measure(|| {
                app.simulate_window_resize(window.into(), size(px(width), px(VIEWPORT_HEIGHT)));
                None
            });
            let wraps = window
                .read_with(&app, |view, _| {
                    view.first_text
                        .as_ref()
                        .and_then(|layout| layout.line_layout_for_index(0))
                        .expect("lay out the first wrapped label")
                        .wrap_boundaries
                        .len()
                })
                .expect("read the resized GPUI view");
            assert_eq!(wraps, usize::from(narrow), "wrap at {width}px");
            measurement
        },
    )
}

struct RebuiltView {
    highlight: bool,
}

impl Render for RebuiltView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .grid()
            .grid_cols(20)
            .grid_rows(25)
            .children((0..500).map(|node| {
                let fill = if node == 250 && self.highlight {
                    HIGHLIGHT
                } else {
                    FILL
                };
                div().bg(rgb(fill))
            }))
    }
}

fn rebuild() -> Report {
    let (app, window) = test_window(VIEWPORT_WIDTH, VIEWPORT_HEIGHT, |_| RebuiltView {
        highlight: false,
    });
    let window: AnyWindowHandle = window.into();
    sample(
        "B7",
        "One fill property edit and GPUI root replacement, rebuilding 500 children through CPU layout and scene construction. Runtime baseline with no source parser or view state reconciliation.",
        |frame| {
            measure(|| {
                app.update(|cx| {
                    window
                        .update(cx, |_, window, cx| {
                            window.replace_root(cx, |_, _| RebuiltView {
                                highlight: frame.is_multiple_of(2),
                            });
                        })
                        .expect("replace the GPUI root view");
                });
                None
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_both_viewports_with_variable_height_rows() {
        let (mut app, window) = test_window(2.0 * VIEWPORT_WIDTH, VIEWPORT_HEIGHT, |_| {
            VirtualRows::new()
        });
        window
            .update(&mut app, |view, _, cx| {
                view.scroll(0);
                cx.notify();
            })
            .expect("scroll the test view");
        window
            .read_with(&app, |view, _| {
                for state in [&view.list, &view.grid] {
                    assert_eq!(state.item_count(), VIRTUAL_ROWS);
                    assert_eq!(state.logical_scroll_top().item_ix, 1);
                    let row = state.bounds_for_item(1).expect("lay out the second row");
                    assert_eq!(row.size.height, px(17.0));
                    assert_eq!(row.top(), px(16.0 - B4_Y_STEP as f32));
                    assert!(state.bounds_for_item(VIRTUAL_ROWS - 1).is_none());
                }
                assert_eq!(view.left, B4_X_STEP as f32);
            })
            .expect("read both scrolled viewports");
    }
}
