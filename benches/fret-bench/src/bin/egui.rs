//! Headless egui UI passes and CPU tessellation at one pixel per point.
//! Texture deltas are discarded after tessellation. This path has no native GPU command counters.

#![forbid(unsafe_code)]

use std::{hint::black_box, sync::Arc};

use egui::scroll_area::ScrollBarVisibility;
use egui::{
    Color32, Context, FontId, Grid, Label, Margin, Pos2, RawInput, Rect, RichText, ScrollArea,
    TextEdit, Ui, Vec2,
};
use fret_bench::{
    B4_X_STEP, B4_Y_STEP, B5_WIDTHS, Gpu, Report, WORKLOADS,
    accessibility::Consumer,
    fixtures::{
        CARD_SIZE, GRID_FILL, PAGE_CARDS, PAGE_COLUMNS, ROW_HEIGHT, SCROLL_STEP, WIRE_COUNT,
        page_label, row_label, row_window, wire_points,
    },
    measure, print_reports, sample, scroll_offset, wanted,
};
use serde_json::json;

const GRID_SIDE: usize = 100;
const TILE_SIZE: f32 = 12.0;
const VIEWPORT_WIDTH: f32 = 960.0;
const VIEWPORT_HEIGHT: f32 = 768.0;
const FILL: Color32 = Color32::from_rgb(89, 124, 149);
const ACCENT: Color32 = Color32::from_rgb(231, 124, 149);

fn main() {
    let mut reports: Vec<_> = WORKLOADS
        .into_iter()
        .filter(|id| wanted(id))
        .map(|id| match id {
            "B1" => tiles(false),
            "B2" => tiles(true),
            "B3" => selection(),
            "B4" => scrolling(),
            "B5" => resizing(),
            "B6" => Report::skip(id, "egui has no native reactive DAG API"),
            "B7" => rebuild(),
            _ => Report::skip(id, "No egui implementation is registered for this workload"),
        })
        .collect();
    for (id, workload) in [
        ("PageSwitchCold", cold_page as fn(&'static str) -> Report),
        ("Retained10k", steady_grid),
        ("List10k", virtual_list),
        ("Wires1000", wires),
        ("A11yIdleOff", a11y_steady),
        ("A11yIdleOn", a11y_steady),
        ("A11yScroll100kOff", virtual_list),
        ("A11yScroll100kOn", virtual_list),
    ] {
        if wanted(id) {
            reports.push(workload(id));
        }
    }
    print_reports("egui", &reports);
}

fn sample_ui(
    id: &'static str,
    scope: &'static str,
    mut draw: impl FnMut(&Context, usize),
) -> Report {
    let context = Context::default();
    sample(id, scope, |frame| {
        measure(|| {
            draw(&context, frame);
            None::<Gpu>
        })
    })
}

fn frame_input(size: Vec2) -> RawInput {
    RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
        predicted_dt: 1.0 / 120.0,
        ..Default::default()
    }
}

fn run_frame(context: &Context, size: Vec2, draw: impl FnMut(&mut Ui)) {
    matrix_frame(context, size, draw);
}

fn matrix_frame(
    context: &Context,
    size: Vec2,
    draw: impl FnMut(&mut Ui),
) -> Option<accesskit::TreeUpdate> {
    let mut output = context.run_ui(frame_input(size), draw);
    let shapes = std::mem::take(&mut output.shapes);
    let meshes = context.tessellate(shapes, output.pixels_per_point);
    let update = output.platform_output.accesskit_update.take();
    output.drop_without_applying_deltas();
    debug_assert!(!meshes.is_empty());
    drop(black_box(meshes));
    update
}

const MATRIX_SIZE: Vec2 = egui::vec2(VIEWPORT_WIDTH, VIEWPORT_HEIGHT);
const MATRIX_FILL: Color32 = Color32::from_rgb(GRID_FILL[0], GRID_FILL[1], GRID_FILL[2]);

fn matrix_context(accessibility: bool) -> Context {
    let context = Context::default();
    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        "Noto Sans".into(),
        Arc::new(egui::FontData::from_static(ttf_noto_sans::REGULAR)),
    );
    for family in fonts.families.values_mut() {
        family.push("Noto Sans".into());
    }
    context.set_fonts(fonts);
    if accessibility {
        context.enable_accesskit();
    } else {
        context.disable_accesskit();
    }
    context
}

fn cold_page(id: &'static str) -> Report {
    let labels: [_; PAGE_CARDS] = std::array::from_fn(page_label);
    sample(id, "Fresh egui context, first immediate layout and shaping of 64 cards with host labels, then CPU tessellation", |_| {
        let context = matrix_context(false);
        measure(|| {
            matrix_frame(&context, MATRIX_SIZE, |ui| {
                for (index, label) in labels.iter().enumerate() {
                    let min = egui::pos2((index % PAGE_COLUMNS) as f32 * 236.0, (index / PAGE_COLUMNS) as f32 * 48.0);
                    let card = Rect::from_min_size(min, CARD_SIZE.into());
                    ui.painter().rect_filled(card, 0.0, MATRIX_FILL);
                    let painted = ui.painter().text(min, egui::Align2::LEFT_TOP, label, FontId::proportional(12.0), Color32::WHITE);
                    assert!(painted.width() > 0.0);
                    let accent = Rect::from_min_size(min + egui::vec2(0.0, 14.0), egui::vec2(44.0, 3.0));
                    ui.painter().rect_filled(accent, 0.0, ACCENT);
                }
            });
            None
        })
    }).with_details(json!({"cards": PAGE_CARDS, "retained_widget_nodes": null}))
}

fn steady_grid(id: &'static str) -> Report {
    let context = matrix_context(false);
    sample(id, "One fill change in an immediate 99 × 100 box grid with a root and 99 row groups. egui placement, painting and CPU tessellation", |frame| {
        measure(|| {
            matrix_frame(&context, MATRIX_SIZE, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                for row in 0..99 {
                    ui.horizontal(|ui| {
                        for column in 0..100 {
                            let (_, rect) = ui.allocate_space(egui::vec2(9.0, 7.0));
                            let color = if row == 98 && column == 99 && frame.is_multiple_of(2) { Color32::WHITE } else { MATRIX_FILL };
                            ui.painter().rect_filled(rect, 0.0, color);
                        }
                    });
                }
            });
            None
        })
    }).with_details(json!({"logical_elements": 10_000, "retained_widget_tree_heap_bytes": null}))
}

fn a11y_steady(id: &'static str) -> Report {
    let enabled = id.ends_with("On");
    let context = matrix_context(enabled);
    let mut consumer = Consumer::default();
    sample(id, "Paint-only 32 × 16 indicator change and a static 'Hold Space to cast' label. Immediate egui layout, CPU tessellation and AccessKit consumer when enabled", |frame| {
        let measurement = measure(|| {
            if let Some(update) = matrix_frame(&context, MATRIX_SIZE, |ui| {
                let (_, rect) = ui.allocate_space(egui::vec2(32.0, 16.0));
                ui.painter().rect_filled(rect, 0.0, if frame.is_multiple_of(2) { Color32::WHITE } else { MATRIX_FILL });
                ui.label(RichText::new("Hold Space to cast").font(FontId::proportional(12.0)));
            }) {
                consumer.apply(update);
            }
            None
        });
        assert_eq!(consumer.tree.is_some(), enabled);
        if let Some(tree) = &consumer.tree {
            assert!(contains_prompt(tree.state().root()));
        }
        if frame + 1 == fret_bench::warmup() {
            consumer.updates = 0;
            consumer.peak_nodes = 0;
        }
        measurement
    }).with_details(json!({"accesskit_active": enabled, "sampled_updates": consumer.updates, "update_nodes_max": consumer.peak_nodes}))
}

fn contains_prompt(node: accesskit_consumer::NodeRef<'_>) -> bool {
    node.data().value() == Some("Hold Space to cast")
        || node.data().label() == Some("Hold Space to cast")
        || node.children().any(contains_prompt)
}

fn virtual_list(id: &'static str) -> Report {
    let enabled = id.ends_with("On");
    let rows = if id == "List10k" { 10_000 } else { 100_000 };
    let context = matrix_context(enabled);
    let mut consumer = Consumer::default();
    let limit = rows as f32 * ROW_HEIGHT - VIEWPORT_HEIGHT;
    let mut materialized = 0;
    sample(id, "29 px steps through a 960 × 768 viewport with 24 px labeled rows. egui ScrollArea window, CPU tessellation and AccessKit consumer when enabled", |frame| {
        let y = scroll_offset(frame, SCROLL_STEP, f64::from(limit)) as f32;
        let measurement = measure(|| {
            if let Some(update) = matrix_frame(&context, MATRIX_SIZE, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ScrollArea::vertical().vertical_scroll_offset(y).animated(false).auto_shrink(false)
                    .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden).content_margin(Margin::ZERO)
                    .show_viewport(ui, |ui, viewport| {
                        let origin = ui.max_rect().min.to_vec2();
                        ui.set_min_size(egui::vec2(VIEWPORT_WIDTH, rows as f32 * ROW_HEIGHT));
                        let visible = row_window(viewport.top(), viewport.height(), rows);
                        assert_eq!(visible.start, row_window(y, VIEWPORT_HEIGHT, rows).start);
                        let band = visible.start.saturating_sub(2)..(visible.end + 2).min(rows);
                        materialized = band.len();
                        for row in band {
                            let rect = Rect::from_min_size(egui::pos2(0.0, row as f32 * ROW_HEIGHT) + origin, egui::vec2(VIEWPORT_WIDTH, ROW_HEIGHT));
                            ui.painter().rect_filled(rect, 0.0, MATRIX_FILL);
                            ui.push_id(row, |ui| {
                                ui.put(rect, Label::new(RichText::new(row_label(row)).font(FontId::proportional(12.0))));
                            });
                        }
                    });
            }) {
                consumer.apply(update);
            }
            None
        });
        assert!(materialized > 0 && materialized <= 37);
        assert_eq!(consumer.tree.is_some(), enabled);
        if frame + 1 == fret_bench::warmup() {
            consumer.updates = 0;
            consumer.peak_nodes = 0;
        }
        measurement
    }).with_details(json!({"model_rows": rows, "materialized_rows_last_frame": materialized, "accesskit_active": enabled, "sampled_updates": consumer.updates, "update_nodes_max": consumer.peak_nodes}))
}

fn wires(id: &'static str) -> Report {
    let context = matrix_context(false);
    sample(
        id,
        "Generate and CPU tessellate the same 1,000 moving cubic 2 px strokes with egui's painter",
        |frame| {
            measure(|| {
                matrix_frame(&context, MATRIX_SIZE, |ui| {
                    for wire in 0..WIRE_COUNT {
                        ui.painter()
                            .add(egui::epaint::CubicBezierShape::from_points_stroke(
                                wire_points(wire, frame).map(Into::into),
                                false,
                                Color32::TRANSPARENT,
                                egui::Stroke::new(2.0, Color32::WHITE),
                            ));
                    }
                });
                None
            })
        },
    )
    .with_details(json!({"wires": WIRE_COUNT}))
}

fn tiles(edit_text: bool) -> Report {
    let (id, scope) = if edit_text {
        (
            "B2",
            "100 × 100 tile UI pass with one clipped A/AA edit, native text layout and CPU tessellation",
        )
    } else {
        (
            "B1",
            "100 × 100 tile UI pass with one fill update, 2,000 labels and CPU tessellation",
        )
    };
    sample_ui(id, scope, |context, frame| {
        run_frame(context, Vec2::splat(GRID_SIDE as f32 * TILE_SIZE), |ui| {
            let alternate = frame.is_multiple_of(2);
            let painter = ui.painter();
            let font = FontId::monospace(10.0);
            let label = painter.layout_no_wrap("A".into(), font.clone(), Color32::WHITE);
            let edited_label = if edit_text && alternate {
                painter.layout_no_wrap("AA".into(), font, Color32::WHITE)
            } else {
                Arc::clone(&label)
            };

            for row in 0..GRID_SIDE {
                for column in 0..GRID_SIDE {
                    let index = row * GRID_SIDE + column;
                    let min = egui::pos2(column as f32 * TILE_SIZE, row as f32 * TILE_SIZE);
                    let rect = Rect::from_min_size(min, Vec2::splat(TILE_SIZE));
                    let color = if !edit_text && alternate && index == GRID_SIDE * GRID_SIDE - 1 {
                        ACCENT
                    } else {
                        FILL
                    };
                    painter.rect_filled(rect, 0.0, color);

                    if index == 0 {
                        painter.with_clip_rect(rect).galley(
                            min,
                            Arc::clone(&edited_label),
                            Color32::WHITE,
                        );
                    } else if index.is_multiple_of(5) {
                        painter.galley(min, Arc::clone(&label), Color32::WHITE);
                    }
                }
            }
        });
    })
}

fn selection() -> Report {
    sample_ui(
        "B3",
        "10,000-row immediate layout and selection move with CPU tessellation of visible rows",
        |context, frame| {
            run_frame(context, egui::vec2(VIEWPORT_WIDTH, VIEWPORT_HEIGHT), |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let selected = (frame + 1) % 2;
                let size = egui::vec2(ui.available_width(), 20.0);
                for row in 0..10_000 {
                    let (_, rect) = ui.allocate_space(size);
                    if ui.is_rect_visible(rect) {
                        let color = if row == selected { ACCENT } else { FILL };
                        ui.painter().rect_filled(rect, 0.0, color);
                    }
                }
            });
        },
    )
}

fn scrolling() -> Report {
    const ROWS: usize = 100_000;
    const COLUMNS: usize = 100;
    const COLUMN_WIDTH: f32 = 96.0;

    let mut row_edges = Vec::with_capacity(ROWS + 1);
    row_edges.push(0.0);
    let mut height = 0.0;
    for row in 0..ROWS {
        height += (16 + row % 17) as f32;
        row_edges.push(height);
    }
    let x_limit = COLUMN_WIDTH * COLUMNS as f32 - VIEWPORT_WIDTH;
    let y_limit = height - VIEWPORT_HEIGHT;

    sample_ui(
        "B4",
        "Two 960 × 768 scroll panes with 100,000 variable-height rows each. Visible list and 2D grid painting and CPU tessellation",
        |context, frame| {
            let x = scroll_offset(frame, B4_X_STEP, f64::from(x_limit)) as f32;
            let y = scroll_offset(frame, B4_Y_STEP, f64::from(y_limit)) as f32;
            let viewport = egui::vec2(2.0 * VIEWPORT_WIDTH, VIEWPORT_HEIGHT);
            run_frame(context, viewport, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.columns_const(|[list, grid]| {
                    scroll_pane(
                        list,
                        "list",
                        &row_edges,
                        1,
                        VIEWPORT_WIDTH,
                        Vec2::new(0.0, y),
                    );
                    scroll_pane(
                        grid,
                        "grid",
                        &row_edges,
                        COLUMNS,
                        COLUMN_WIDTH,
                        Vec2::new(x, y),
                    );
                });
            });
        },
    )
}

fn scroll_pane(
    ui: &mut Ui,
    id: &str,
    row_edges: &[f32],
    columns: usize,
    column_width: f32,
    offset: Vec2,
) {
    let rows = row_edges.len() - 1;
    ScrollArea::new([columns > 1, true])
        .id_salt(id)
        .auto_shrink(false)
        .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
        .content_margin(Margin::ZERO)
        .scroll_offset(offset)
        .animated(false)
        .show_viewport(ui, |ui, viewport| {
            let origin = ui.max_rect().min.to_vec2();
            ui.set_min_size(egui::vec2(columns as f32 * column_width, row_edges[rows]));

            // show_rows assumes uniform row heights. Use the supplied viewport with prefix offsets.
            let first_row = row_edges
                .partition_point(|&edge| edge <= viewport.top())
                .saturating_sub(1);
            let end_row = row_edges
                .partition_point(|&edge| edge < viewport.bottom())
                .min(rows);
            let first_column = (viewport.left() / column_width).floor() as usize;
            let end_column = ((viewport.right() / column_width).ceil() as usize).min(columns);

            for row in first_row..end_row {
                for column in first_column..end_column {
                    let left = column as f32 * column_width;
                    let rect = Rect::from_min_max(
                        egui::pos2(left, row_edges[row]),
                        egui::pos2(left + column_width, row_edges[row + 1]),
                    )
                    .translate(origin);
                    let color = if (row + column).is_multiple_of(2) {
                        FILL
                    } else {
                        ACCENT
                    };
                    ui.painter().rect_filled(rect, 0.0, color);
                }
            }
        });
}

fn resizing() -> Report {
    sample_ui(
        "B5",
        "960/992 × 768 resize through 500 nested grid, column and label elements. Native text wrap and CPU tessellation",
        |context, frame| {
            let width = B5_WIDTHS[frame % 2] as f32;
            run_frame(context, egui::vec2(width, VIEWPORT_HEIGHT), resize_view);
        },
    )
}

fn resize_view(ui: &mut Ui) {
    const GAP: f32 = 2.0;
    const COLUMNS: usize = 5;
    const CARDS: usize = 83;

    let width = ui.available_width();
    let card_width = (width - (COLUMNS - 1) as f32 * GAP) / COLUMNS as f32;
    let label_width = (card_width - GAP) / 2.0;
    let spacing = Vec2::splat(GAP);
    // The bundled monospace font at this size gives the same roughly 8-point glyph advance.
    let label = RichText::new("AAAAA AAAAAA").font(FontId::monospace(13.3));

    // Each viewport width has its own cached column measurements in egui's Grid.
    Grid::new(("cards", width as u32))
        .num_columns(COLUMNS)
        .spacing(spacing)
        .min_col_width(card_width)
        .max_col_width(card_width)
        .show(ui, |ui| {
            for card in 0..CARDS {
                ui.vertical(|ui| {
                    ui.set_width(card_width);
                    Grid::new((card, width as u32))
                        .num_columns(2)
                        .spacing(spacing)
                        .min_col_width(label_width)
                        .max_col_width(label_width)
                        .show(ui, |ui| {
                            for _ in 0..2 {
                                ui.add(Label::new(label.clone()).wrap().selectable(false));
                                ui.add(Label::new(label.clone()).wrap().selectable(false));
                                ui.end_row();
                            }
                        });
                });
                if (card + 1).is_multiple_of(COLUMNS) {
                    ui.end_row();
                }
            }
        });
}

fn rebuild() -> Report {
    const DRAFT_ROW: usize = 20;

    let mut rows = vec![String::from("saved"); 500];
    rows[DRAFT_ROW] = String::from("draft");
    let fills = [Color32::from_rgb(64, 80, 96), Color32::from_rgb(48, 64, 80)];

    sample_ui(
        "B7",
        "The precompiled Rust view changes one background, rebuilds 500 editable rows and tessellates on the CPU",
        |context, frame| {
            run_frame(context, egui::vec2(VIEWPORT_WIDTH, VIEWPORT_HEIGHT), |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let mut scroll = ScrollArea::vertical()
                    .auto_shrink(false)
                    .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
                    .content_margin(Margin::ZERO);
                if frame == 0 {
                    scroll = scroll.vertical_scroll_offset(240.0);
                }
                scroll.show(ui, |ui| {
                    for (row, value) in rows.iter_mut().enumerate() {
                        let mut editor = TextEdit::singleline(value)
                            .id_salt(("editor", row))
                            .desired_width(f32::INFINITY)
                            .min_size(egui::vec2(0.0, 24.0));
                        if row == 0 {
                            editor = editor.background_color(fills[frame % 2]);
                        }
                        let response = ui.add(editor);
                        if frame == 0 && row == DRAFT_ROW {
                            response.request_focus();
                        }
                    }
                });
            });
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_resize_reflows_grid_labels() {
        let context = Context::default();
        for (width, expected_lines) in [(960.0, 2), (992.0, 1), (960.0, 2)] {
            let output =
                context.run_ui(frame_input(egui::vec2(width, VIEWPORT_HEIGHT)), resize_view);
            let line_counts: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.rows.len()),
                    _ => None,
                })
                .collect();
            output.drop_without_applying_deltas();
            assert!(!line_counts.is_empty());
            assert!(line_counts.iter().all(|&lines| lines == expected_lines));
        }
    }
}
