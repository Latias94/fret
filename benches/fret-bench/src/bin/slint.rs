//! Headless Slint workloads using its software renderer and runtime compiler.

use std::{
    cell::Cell,
    fmt::Write,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
};

use fret_bench::{
    B4_X_STEP, B4_Y_STEP, B5_WIDTHS, B6_DIAMONDS, B6_SEEDS, Report, WORKLOADS, measure,
    print_reports, sample, scroll_offset, wanted,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, set_platform, update_timers_and_animations};
use slint::{
    Color, Model, ModelRc, PhysicalSize, PlatformError, Rgb8Pixel, SharedString, VecModel,
};
use slint_interpreter::{Compiler, ComponentInstance, Value};

const TILES: &str = r#"
    export component TileView inherits Window {
        in property <brush> tile-fill: #224466;
        in property <string> label-text: "A";

        for _[i] in 10000: Rectangle {
            x: mod(i, 100) * 12px;
            y: floor(i / 100) * 12px;
            width: 12px;
            height: 12px;
            background: i == 9999 ? root.tile-fill : #224466;
        }

        for _[i] in 2000: Text {
            x: mod(i, 20) * 60px;
            y: floor(i / 20) * 12px;
            width: 12px;
            height: 12px;
            text: i == 0 ? root.label-text : "A";
            font-size: 8px;
            color: #ffffff;
            vertical-alignment: top;
            overflow: clip;
        }
    }
"#;

const SELECTION: &str = r#"
    export component SelectionView inherits Window {
        in property <[bool]> selected;

        for selected[i] in root.selected: Rectangle {
            x: 0px;
            y: i * 20px;
            width: root.width;
            height: 20px;
            background: selected ? #446699 : #224466;
        }
    }
"#;

const SCROLL: &str = r#"
    import { ListView } from "std-widgets.slint";

    component VirtualRows inherits ListView {
        in property <int> columns: 1;
        in property <length> cell-width: root.width;

        vertical-scrollbar-policy: always-off;
        horizontal-scrollbar-policy: always-off;

        for _[row] in 100000: Rectangle {
            width: root.columns * root.cell-width;
            height: (16 + mod(row, 17)) * 1px;

            for _[column] in root.columns: Rectangle {
                x: column * root.cell-width;
                y: 0px;
                width: root.cell-width;
                height: parent.height;
                background: mod(row + column, 2) == 0 ? #224466 : #446699;
            }
        }
    }

    export component ScrollViewBench inherits Window {
        in-out property <length> list-y <=> list.viewport-y;
        in-out property <length> grid-x <=> grid.viewport-x;
        in-out property <length> grid-y <=> grid.viewport-y;

        list := VirtualRows {
            x: 0px;
            y: 0px;
            width: 960px;
            height: root.height;
        }

        grid := VirtualRows {
            x: 960px;
            y: 0px;
            width: 960px;
            height: root.height;
            columns: 100;
            cell-width: 96px;
        }
    }
"#;

const RESIZE: &str = r#"
    component WrappedLabel inherits Text {
        text: "AAAAA AAAAAA";
        font-family: "Ahem";
        font-size: 8px;
        color: #ffffff;
        wrap: word-wrap;
        vertical-alignment: top;
        horizontal-stretch: 1;
        vertical-stretch: 1;
    }

    export component ResizeView inherits Window {
        background: #172635;

        VerticalLayout {
            padding: 0px;
            spacing: 0px;

            GridLayout {
                padding: 0px;
                spacing: 2px;

                for _[i] in 83: VerticalLayout {
                    row: floor(i / 5);
                    col: mod(i, 5);
                    padding: 0px;
                    spacing: 0px;

                    GridLayout {
                        padding: 0px;
                        spacing: 2px;
                        Row {
                            WrappedLabel { color: i == 0 ? #ff00ff : #ffffff; }
                            WrappedLabel {}
                        }
                        Row {
                            WrappedLabel {}
                            WrappedLabel {}
                        }
                    }
                }
            }
        }
    }
"#;

#[derive(Clone, Default)]
struct HeadlessPlatform(Rc<Cell<Weak<MinimalSoftwareWindow>>>);

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        self.0.set(Rc::downgrade(&window));
        Ok(window)
    }
}

struct Offscreen {
    window: Rc<MinimalSoftwareWindow>,
    pixels: Vec<Rgb8Pixel>,
    stride: usize,
}

impl Offscreen {
    fn new(platform: &HeadlessPlatform, max_width: u32, height: u32) -> Self {
        let window = platform
            .0
            .take()
            .upgrade()
            .expect("Slint created an offscreen window");
        let stride = max_width as usize;
        Self {
            window,
            pixels: vec![Rgb8Pixel::default(); stride * height as usize],
            stride,
        }
    }

    fn resize(&self, width: u32, height: u32) {
        self.window
            .window()
            .set_size(PhysicalSize::new(width, height));
    }

    fn draw(&mut self) {
        update_timers_and_animations();
        assert!(
            self.window.draw_if_needed(|renderer| {
                let region = renderer.render(&mut self.pixels, self.stride);
                let size = region.bounding_box_size();
                assert!(
                    size.width > 0 && size.height > 0,
                    "Slint drew an empty region"
                );
            }),
            "Slint did not schedule a redraw",
        );
    }
}

fn tile_update(platform: &HeadlessPlatform, id: &'static str) -> Report {
    let ui = instantiate(&Compiler::new(), TILES.into(), "TileView");
    let mut target = Offscreen::new(platform, 1200, 1200);
    target.resize(1200, 1200);
    target.draw();

    if id == "B1" {
        let fills = [
            Color::from_rgb_u8(68, 102, 153),
            Color::from_rgb_u8(34, 68, 102),
        ];
        sample(
            id,
            "10k tiles and 2k labels; interpreter fill binding update and partial software raster",
            |frame| {
                measure(|| {
                    ui.set_property("tile-fill", fills[frame % 2].into())
                        .expect("update tile fill");
                    target.draw();
                    None
                })
            },
        )
    } else {
        let labels = ["AA", "A"].map(SharedString::from);
        sample(
            id,
            "10k tiles and 2k labels; interpreter A/AA edit, clipped text shaping and partial software raster",
            |frame| {
                measure(|| {
                    ui.set_property("label-text", labels[frame % 2].clone().into())
                        .expect("edit tile label");
                    target.draw();
                    None
                })
            },
        )
    }
}

fn selection_move(platform: &HeadlessPlatform) -> Report {
    let ui = instantiate(&Compiler::new(), SELECTION.into(), "SelectionView");
    let mut selected = 11;
    let mut rows = vec![false; 10_000];
    rows[selected] = true;
    let model = Rc::new(VecModel::from(rows));
    ui.set_property("selected", Value::from(ModelRc::from(model.clone())))
        .expect("set selection model");
    let mut target = Offscreen::new(platform, 960, 768);
    target.resize(960, 768);
    target.draw();

    sample(
        "B3",
        "10k retained interpreter rows; two visible VecModel row updates and partial software raster",
        |frame| {
            measure(|| {
                let next = 11 + (frame + 1) % 2;
                model.set_row_data(selected, false);
                model.set_row_data(next, true);
                selected = next;
                target.draw();
                None
            })
        },
    )
}

fn scroll(platform: &HeadlessPlatform) -> Report {
    let ui = instantiate(&Compiler::new(), SCROLL.into(), "ScrollViewBench");
    let mut target = Offscreen::new(platform, 1920, 768);
    target.resize(1920, 768);
    target.draw();

    let total_height: usize = (0..100_000).map(|row| 16 + row % 17).sum();
    sample(
        "B4",
        "Two 960 x 768 ListViews with 100k variable-height rows each; list and 100-column grid scroll plus software raster; vertical virtualization only",
        |frame| {
            let x = -scroll_offset(frame, B4_X_STEP, 100.0 * 96.0 - 960.0);
            let y = -scroll_offset(frame, B4_Y_STEP, (total_height - 768) as f64);
            measure(|| {
                ui.set_property("list-y", y.into()).expect("scroll list");
                ui.set_property("grid-y", y.into())
                    .expect("scroll grid vertically");
                ui.set_property("grid-x", x.into())
                    .expect("scroll grid horizontally");
                target.draw();
                None
            })
        },
    )
}

fn resize(platform: &HeadlessPlatform) -> Report {
    use slint::fontique_07::{fontique::Blob, shared_collection};

    let fonts = shared_collection().register_fonts(Blob::new(Arc::new(font_test_data::AHEM)), None);
    assert!(!fonts.is_empty(), "registered the B5 test font");
    let _ui = instantiate(&Compiler::new(), RESIZE.into(), "ResizeView");
    let mut target = Offscreen::new(platform, B5_WIDTHS[1], 768);
    target.resize(B5_WIDTHS[1], 768);
    target.draw();

    sample(
        "B5",
        "960/992 × 768 resize; 500 interpreter box-layout, grid and Ahem wrapped text nodes; software raster",
        |frame| {
            let width = B5_WIDTHS[frame % 2];
            let lines = [2, 1][frame % 2];
            let measurement = measure(|| {
                target.resize(width, 768);
                target.draw();
                None
            });
            // The first label is magenta so its ink can be counted separately from other rows.
            let mut ink_above = false;
            let painted_lines = target
                .pixels
                .chunks_exact(target.stride)
                .take(32)
                .map(|row| {
                    row[..94]
                        .iter()
                        .any(|pixel| pixel.r > 200 && pixel.b > 200 && pixel.g < 50)
                })
                .filter(|&ink| {
                    let was_ink = std::mem::replace(&mut ink_above, ink);
                    ink && !was_ink
                })
                .count();
            assert_eq!(painted_lines, lines, "wrapped lines at {width}px");
            measurement
        },
    )
}

fn instantiate(compiler: &Compiler, source: String, name: &str) -> ComponentInstance {
    let path = PathBuf::from("benchmark.slint");
    let result = pollster::block_on(compiler.build_from_source(source, path));
    let definition = result.component(name).unwrap_or_else(|| {
        let diagnostics = result
            .diagnostics()
            .map(|diagnostic| diagnostic.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        panic!("compile Slint component {name}:\n{diagnostics}");
    });
    definition
        .create()
        .expect("create interpreted Slint component")
}

fn diamond_graph() -> Report {
    let mut source = String::from(
        "export component DiamondGraph inherits Window {\n    in property <int> seed;\n",
    );
    let mut input = "seed".to_string();
    for i in 0..B6_DIAMONDS {
        let fork = if i == 0 { "mod(seed, 2)" } else { &input };
        writeln!(source, "    property <int> left-{i}: {fork} + 1;").unwrap();
        writeln!(source, "    property <int> right-{i}: {fork} + 3;").unwrap();
        input = format!("join-{i}");
        let output = if i + 1 == B6_DIAMONDS { "out " } else { "" };
        writeln!(
            source,
            "    {output}property <int> {input}: (left-{i} + right-{i}) / 2;"
        )
        .unwrap();
    }
    source.push('}');

    let ui = instantiate(&Compiler::new(), source, "DiamondGraph");
    update_timers_and_animations();
    let base = 2 * B6_DIAMONDS as i32;
    assert_eq!(ui.get_property(&input).unwrap(), Value::from(base));

    sample(
        "B6",
        "Interpreter seed write and lazy terminal read through all 333 diamonds in the 1,000-property DAG",
        |frame| {
            let seed = B6_SEEDS[frame % B6_SEEDS.len()];
            let mut result = Value::Void;
            let measurement = measure(|| {
                ui.set_property("seed", seed.into())
                    .expect("update the diamond root");
                result = ui
                    .get_property(&input)
                    .expect("evaluate the diamond terminal");
                None
            });
            assert_eq!(result, Value::from(base + seed));
            measurement
        },
    )
}

fn reload_source(fill: &str) -> String {
    let mut source = format!(
        "export component ReloadView inherits Window {{\n\
         width: 960px; height: 768px;\n\
         out property <brush> edited-color: edited-row.color;\n\
         Flickable {{\n\
         viewport-height: 11976px; viewport-width: 960px;\n\
         edited-row := TextInput {{ x: 0px; y: 0px; width: 960px; height: 24px; text: \"saved\"; color: {fill}; }}\n"
    );
    for i in 1..499 {
        let y = i * 24;
        writeln!(
            source,
            "TextInput {{ x: 0px; y: {y}px; width: 960px; height: 24px; text: \"saved\"; }}"
        )
        .unwrap();
    }
    source.push_str("}\n}");
    source
}

fn rebuild() -> Report {
    let compiler = Compiler::new();
    let sources = ["#405060", "#304050"].map(reload_source);
    let colors = [
        Color::from_rgb_u8(64, 80, 96),
        Color::from_rgb_u8(48, 64, 80),
    ];
    let mut ui = instantiate(&compiler, sources[1].clone(), "ReloadView");
    update_timers_and_animations();

    sample(
        "B7",
        "500 authored Slint nodes (Flickable and 499 TextInputs); one color literal edit, runtime parse and compile, create and replace the instance with fresh UI state",
        |frame| {
            let index = frame % 2;
            let source = sources[index].clone();
            let measurement = measure(|| {
                ui = instantiate(&compiler, source, "ReloadView");
                None
            });
            update_timers_and_animations();
            assert_eq!(
                ui.get_property("edited-color")
                    .expect("read the rebuilt text color"),
                Value::from(colors[index]),
            );
            measurement
        },
    )
}

fn main() {
    let platform = HeadlessPlatform::default();
    set_platform(Box::new(platform.clone())).expect("initialize the Slint software backend");

    let reports: Vec<_> = WORKLOADS
        .into_iter()
        .filter(|id| wanted(id))
        .map(|id| match id {
            "B1" | "B2" => tile_update(&platform, id),
            "B3" => selection_move(&platform),
            "B4" => scroll(&platform),
            "B5" => resize(&platform),
            "B6" => diamond_graph(),
            "B7" => rebuild(),
            _ => Report::skip(
                id,
                "No Slint implementation is registered for this workload",
            ),
        })
        .collect();
    print_reports("Slint", &reports);
}
