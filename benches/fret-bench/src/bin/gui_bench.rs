#![forbid(unsafe_code)]

use std::{
    hint::black_box,
    io::Write as _,
    thread,
    time::{Duration, Instant},
};

use cpu_time::ProcessTime;
use fret_bench::{
    FramePacer, Gpu, Report,
    fixtures::{ROW_HEIGHT, row_label},
    fret_support::{
        FrameOutput, WindowedList, compile,
        offscreen::{Offscreen, capture_if_requested, check_glyphs},
        set_path,
    },
    measure, print_reports, sample, sample_with, samples, wanted,
};
use fret_core::{NodeId, NodeKind, PointerButton, PointerId, UiTree, input::PointerPhase};
use fret_data::{
    DataStore, UiValue,
    patch::{MountOptions, MountedBlueprint},
};
use serde_json::json;

#[cfg(feature = "gui_cpu")]
use {
    fret_bench::fret_support::offscreen::write_capture,
    fret_cpu::{CpuFrameStats, CpuTarget, CpuUiRenderer},
    fret_render::{Color, DamageRegion},
    std::path::Path,
};

const SIZE: [u32; 2] = [1280, 800];
const HZ: u32 = 144;
const APP: &str = r#"@fret(1)
extern readonly messages: List<String>
extern readonly metric: String
action sort() = "bench.sort"
style (.message:hover) { bg: #45668b }
template Main {
    col {
        width: 100vw; height: 100vh
        row {
            height: 32px; flex-shrink: 0; bg: #23324b
            box {
                width: 120px; height: 32px; bg: #45668b
                on click => emit sort()
                text { value: "Sort messages"; font-size: 12px; color: #ffffff }
            }
            text { value: metric; width: 160px; font-size: 12px; color: #ffffff }
        }
        col {
            key: "messages"; width: 100%; flex-grow: 1; min-height: 0px
            scroll-axis: "vertical"
            for message in (messages) key (message.self) {
                text {
                    class: "message"
                    value: message; height: 24px; flex-shrink: 0; font-size: 12px; color: #ffffff
                }
            }
        }
    }
}"#;

enum GuiTarget {
    Wgpu(Box<Offscreen>),
    #[cfg(feature = "gui_cpu")]
    Cpu(Box<SoftwareTarget>),
}

impl GuiTarget {
    fn new(size: [u32; 2]) -> Result<Self, String> {
        match std::env::var("FRET_BENCH_GUI_BACKEND")
            .as_deref()
            .unwrap_or("wgpu")
        {
            "wgpu" => Offscreen::new(size, false).map(|gpu| Self::Wgpu(Box::new(gpu))),
            #[cfg(feature = "gui_cpu")]
            "cpu" => Ok(Self::Cpu(Box::new(SoftwareTarget::new(size)))),
            #[cfg(not(feature = "gui_cpu"))]
            "cpu" => panic!("CPU offscreen rendering requires the gui_cpu Cargo feature"),
            backend => panic!("unknown GUI offscreen backend {backend}"),
        }
    }

    fn resize(&mut self, size: [u32; 2]) {
        match self {
            Self::Wgpu(gpu) => gpu.resize(size),
            #[cfg(feature = "gui_cpu")]
            Self::Cpu(cpu) => cpu.resize(size),
        }
    }

    fn render(&mut self, frame: &FrameOutput) -> Option<Gpu> {
        match self {
            Self::Wgpu(gpu) => Some(gpu.render(frame)),
            #[cfg(feature = "gui_cpu")]
            Self::Cpu(cpu) => {
                cpu.render(frame);
                None
            }
        }
    }

    fn receipt(&self) -> serde_json::Value {
        match self {
            Self::Wgpu(gpu) => gpu.receipt(),
            #[cfg(feature = "gui_cpu")]
            Self::Cpu(cpu) => json!({
                "backend": "fret-cpu", "threads": 1, "attachment": "Rgba8Srgb, scale 1.0",
                "damage": "full", "commands_drawn_last_frame": cpu.last.commands_drawn,
                "pixels_touched_last_frame": cpu.last.pixels_touched,
            }),
        }
    }

    fn capture(&self, case: &str) {
        match self {
            Self::Wgpu(gpu) => capture_if_requested(gpu, case),
            #[cfg(feature = "gui_cpu")]
            Self::Cpu(cpu) => {
                if let Some(directory) = std::env::var_os("FRET_BENCH_CAPTURE_DIR") {
                    write_capture(Path::new(&directory), case, cpu.size, &cpu.pixels, false);
                }
            }
        }
    }
}

#[cfg(feature = "gui_cpu")]
struct SoftwareTarget {
    renderer: CpuUiRenderer,
    size: [u32; 2],
    pixels: Vec<u8>,
    last: CpuFrameStats,
}

#[cfg(feature = "gui_cpu")]
impl SoftwareTarget {
    fn new(size: [u32; 2]) -> Self {
        let mut target = Self {
            renderer: CpuUiRenderer::new(),
            size: [0, 0],
            pixels: Vec::new(),
            last: CpuFrameStats::default(),
        };
        target.renderer.set_clear_color(Color::BLACK);
        target.resize(size);
        target
    }

    fn resize(&mut self, size: [u32; 2]) {
        self.size = size;
        self.pixels
            .resize(size[0] as usize * size[1] as usize * 4, 0);
    }

    fn render(&mut self, frame: &FrameOutput) {
        let [width, height] = self.size;
        self.last = self
            .renderer
            .render(
                &frame.list,
                CpuTarget {
                    pixels: &mut self.pixels,
                    width,
                    height,
                    stride: width as usize * 4,
                    format: Default::default(),
                    scale_factor: 1.0,
                },
                DamageRegion::FULL,
                &frame.text,
            )
            .expect("rasterize GUI benchmark frame");
        assert_eq!(self.last.missing_glyphs, 0);
        assert!(self.last.commands_drawn > 0);
    }
}

struct App {
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    messages: NodeId,
    order: [UiValue; 2],
    reversed: bool,
    expected_first: String,
    metric: u64,
}

impl App {
    fn new(rows: usize) -> Self {
        let program = compile(APP, &[]);
        let order: [UiValue; 2] = [false, true].map(|reversed| {
            (0..rows)
                .map(|index| row_label(if reversed { rows - index - 1 } else { index }).into())
                .collect::<Vec<UiValue>>()
                .into()
        });
        let mut store = DataStore::new();
        set_path(&mut store, "messages", order[0].clone());
        set_path(&mut store, "metric", "Update 0");
        let mut tree = UiTree::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let messages = tree
            .find_by_key(mount.root(), "messages")
            .expect("eager list");
        assert_eq!(tree.children(messages).len(), rows);
        Self {
            tree,
            store,
            mount,
            messages,
            order,
            reversed: false,
            expected_first: row_label(rows - 1),
            metric: 0,
        }
    }

    fn sort(&mut self) {
        let root = self.mount.root();
        for event in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let _ = self.tree.dispatch(
                root,
                event.at(PointerId::Mouse, [16.0, 16.0]),
                Default::default(),
            );
        }
        let actions = self.store.drain_actions(&mut self.tree);
        assert_eq!(actions.len(), 1, "sort click reached the authored handler");
        self.reversed = !self.reversed;
        set_path(
            &mut self.store,
            "messages",
            self.order[usize::from(self.reversed)].clone(),
        );
    }

    fn update_metric(&mut self, frame: usize) {
        let metric = frame as u64 * 10 / u64::from(HZ);
        if metric != self.metric {
            set_path(&mut self.store, "metric", format!("Update {metric}"));
            self.metric = metric;
        }
    }

    fn draw(&mut self, frame: &mut FrameOutput, size: [u32; 2]) {
        self.store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .expect("publish app changes");
        frame.extract(&mut self.tree, self.mount.root(), size);
    }

    fn check_order(&self) {
        let first = self.tree.children(self.messages)[0];
        let Some(NodeKind::Text(label)) = self.tree.kind(first) else {
            panic!("missing real first row")
        };
        assert_eq!(
            label.as_str(),
            if self.reversed {
                &self.expected_first
            } else {
                "Message 0"
            }
        );
    }
}

fn main() {
    let mut reports = Vec::new();
    for case in [
        "GuiStartup",
        "GuiApp30",
        "GuiApp300",
        "GuiApp3000",
        "GuiList10k",
        "GuiList1m",
        "GuiResize",
    ] {
        if !wanted(case) {
            continue;
        }
        reports.push(match case {
            "GuiStartup" => startup(),
            "GuiApp30" => app(case, 30),
            "GuiApp300" => app(case, 300),
            "GuiApp3000" => app(case, 3000),
            "GuiList10k" => list(case, 10_000),
            "GuiList1m" => list(case, 1_000_000),
            "GuiResize" => app(case, 3000),
            _ => unreachable!(),
        });
    }
    print_reports("gui-bench", &reports);
}

fn startup() -> Report {
    let mut failure = None;
    let mut state = None;
    let report = sample_with(
        "GuiStartup",
        "One cold in-process setup through the first completed offscreen frame. Includes renderer initialization, authored 30-row mount, fonts, layout and first render",
        0,
        1,
        |_| {
            measure(|| {
                let mut target = match GuiTarget::new(SIZE) {
                    Ok(target) => target,
                    Err(reason) => {
                        failure = Some(reason);
                        return None;
                    }
                };
                let mut app = App::new(30);
                let mut frame = FrameOutput::default();
                app.draw(&mut frame, SIZE);
                check_glyphs(&frame.list);
                let stats = target.render(&frame);
                state = Some((target, frame, app));
                stats
            })
        },
    );
    let Some((target, frame, app)) = state else {
        return Report::skip("GuiStartup", failure.expect("adapter failure"));
    };
    if std::env::var_os("FRET_BENCH_STARTUP_MARKER").is_some() {
        println!("FIRST_FRAME");
        std::io::stdout().flush().unwrap();
    }
    let cpu = ProcessTime::now();
    let start = Instant::now();
    thread::sleep(Duration::from_secs(3));
    let idle_wall = start.elapsed();
    let idle_cpu = cpu.elapsed();
    black_box((&frame, &app));
    let idle_rss = memory_stats::memory_stats().map(|value| value.physical_mem);
    target.capture("GuiStartup");
    report.with_details(json!({
        "render_target": target.receipt(), "size_px": SIZE, "idle_wall_seconds": idle_wall.as_secs_f64(),
        "idle_process_cpu_ms": idle_cpu.as_secs_f64() * 1000.0, "idle_rendered_frames": 0,
        "idle_rss_bytes": idle_rss,
        "idle_vram_bytes": null, "idle_os_wakeups": null,
    }))
}

fn app(case: &'static str, rows: usize) -> Report {
    let resize = case == "GuiResize";
    let mut size = if resize { [640, 480] } else { SIZE };
    let mut target = match GuiTarget::new(size) {
        Ok(target) => target,
        Err(reason) => return Report::skip(case, reason),
    };
    let mut app = App::new(rows);
    let mut frame = FrameOutput::default();
    app.draw(&mut frame, size);
    let mut pacer = FramePacer::new(HZ);
    let mut sort_samples = Vec::new();
    let mut settle_samples = Vec::new();
    let report = sample(
        case,
        if resize {
            "144 Hz live attachment and viewport resize, 640 × 480 to 1200 × 800 and back, through offscreen completion. Eager 3,000-row for list and 10 Hz background updates"
        } else {
            "144 Hz eager keyed for list. Inject pointer hover and a real sort click every 12 frames with 10 Hz label updates. Input through offscreen completion"
        },
        |index| {
            let deadline = pacer.start_frame(index);
            let sort = !resize && index.is_multiple_of(12);
            let phase = index % 72;
            let stride = phase.min(72 - phase).min(24) as u32;
            let measurement = measure(|| {
                if sort {
                    app.sort();
                } else if !resize {
                    let point = [20.0 + (index % 12) as f32 * 8.0, 40.0];
                    let event = PointerPhase::Move([8.0, 0.0]).at(PointerId::Mouse, point);
                    let _ = app
                        .tree
                        .dispatch(app.mount.root(), event, Default::default());
                } else {
                    size = [640 + 560 * stride / 24, 480 + 320 * stride / 24];
                    target.resize(size);
                }
                app.update_metric(index);
                app.draw(&mut frame, size);
                target.render(&frame)
            });
            pacer.finish_frame(deadline);
            app.check_order();
            assert_eq!(app.tree.children(app.messages).len(), rows);
            if resize {
                assert_eq!(app.tree.bounds(app.messages).unwrap().width, size[0] as f32);
            }
            if deadline.is_some() && sort {
                sort_samples.push(measurement.elapsed_ms());
            }
            if deadline.is_some() && resize && matches!(phase, 0 | 24 | 48) {
                settle_samples.push(measurement.elapsed_ms());
            }
            measurement
        },
    );
    check_glyphs(&frame.list);
    target.capture(case);
    report.with_details(json!({
        "pacing": pacer.receipt(), "render_target": target.receipt(), "model_rows": rows,
        "retained_nodes": app.tree.len(), "background_target_hz": 10, "background_updates_since_start": app.metric,
        "size_endpoints_px": resize.then_some([[640, 480], [1200, 800]]), "final_size_px": size,
        "sort_samples": sort_samples.len(), "sort_p99_ms": fret_bench::quantile(&mut sort_samples, 990),
        "resize_endpoint_samples": settle_samples.len(), "resize_endpoint_p99_ms": fret_bench::quantile(&mut settle_samples, 990),
    }))
}

fn list(case: &'static str, rows: usize) -> Report {
    let mut target = match GuiTarget::new(SIZE) {
        Ok(target) => target,
        Err(reason) => return Report::skip(case, reason),
    };
    let mut view = WindowedList::new(rows, SIZE);
    let mut frame = FrameOutput::default();
    frame.extract(&mut view.tree, view.root, SIZE);
    let mut pacer = FramePacer::new(HZ);
    let mut offset_min = f32::INFINITY;
    let mut offset_max = 0.0_f32;
    let mut inertial_frames = 0;
    let dt = pacer.dt().as_secs_f32();
    let report = sample(
        case,
        "144 Hz touch-pan fling, hostless scroll tick, sparse @virtual window publication, layout, and offscreen rendering",
        |index| {
            let deadline = pacer.start_frame(index);
            let measurement = measure(|| {
                let step = if (index / 96).is_multiple_of(2) {
                    -ROW_HEIGHT
                } else {
                    ROW_HEIGHT
                };
                let gesture_frame = index % 96;
                let primary = PointerButton::Primary;
                let phase = match gesture_frame {
                    0 => Some(PointerPhase::Down(primary)),
                    1..=12 => Some(PointerPhase::Move([0.0, step])),
                    13 => Some(PointerPhase::Up(primary)),
                    _ => None,
                };
                if let Some(phase) = phase {
                    let position = [80.0, 400.0 + gesture_frame.min(12) as f32 * step];
                    let event = phase.at(PointerId::Touch(1), position);
                    assert!(
                        view.tree
                            .dispatch(view.root, event, Default::default())
                            .consumed
                    );
                }
                let pre_tick = view.offset();
                let _ = view.tree.tick_animations(dt);
                if phase.is_none() && pre_tick != view.offset() && deadline.is_some() {
                    inertial_frames += 1;
                }
                view.update_window(SIZE[1]);
                frame.extract(&mut view.tree, view.root, SIZE);
                target.render(&frame)
            });
            pacer.finish_frame(deadline);
            offset_min = offset_min.min(view.offset());
            offset_max = offset_max.max(view.offset());
            assert!(view.row_at(view.visible.start).is_some());
            assert!(view.retained_nodes() <= 51);
            measurement
        },
    );
    assert!(offset_max > offset_min);
    if samples() >= 96 {
        assert!(inertial_frames > 0, "the fling must advance without input");
    }
    check_glyphs(&frame.list);
    target.capture(case);
    report.with_details(json!({
        "pacing": pacer.receipt(), "render_target": target.receipt(), "model_rows": rows,
        "size_px": SIZE, "retained_nodes": view.retained_nodes(), "scroll_offset_range_px": [offset_min, offset_max], "inertial_frames": inertial_frames,
    }))
}
