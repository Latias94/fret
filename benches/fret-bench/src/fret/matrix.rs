use std::{
    fmt::Write as _,
    hint::black_box,
    path::Path,
    time::{Duration, Instant},
};

use fret_a11y::{
    A11yFrame, Accessibility, GraftTarget, VirtualItem, VirtualViewport, accesskit::TreeId,
};
use fret_bench::{
    FramePacer, Gpu, Report,
    accessibility::Consumer,
    fixtures::{
        CARD_SIZE, PAGE_CARDS, PAGE_SIZE, ROW_HEIGHT, SCROLL_STEP, WIRE_COUNT, page_label,
        wire_points,
    },
    fret_support::{FrameOutput, WindowedList, compile, compile_fretb, retained_grid},
    measure, sample, scroll_offset, wanted, warmup,
};
use fret_canvas::{PathBuilder, StrokeMesh, StrokeOptions};
use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_core::{NodeKind, RichTokenVisual, UiTree, layout::Direction};
use fret_data::{
    DataStore, UiValue,
    i18n::{InputPrompt, L10nRequest, LocalizedPart, Localizer},
    patch::{MountOptions, MountedBlueprint},
    runtime::{BundleMountOptions, FretBundle},
};
use fret_loader::MountProfile;
use fret_render::Color;
use serde_json::json;

const VIEWPORT: [u32; 2] = PAGE_SIZE;
const TARGET: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};

fn fill() -> Color {
    Color::from_srgb8(35, 50, 75, 255)
}

pub(super) fn run(reports: &mut Vec<Report>) {
    for (id, workload) in [
        ("PageSwitchCold", page_switch as fn(&'static str) -> Report),
        ("FixedFoldCold", page_switch),
        ("ScalarDirect", scalar),
        ("Scalar2PC", scalar),
        ("A11yIdleOff", a11y_idle),
        ("A11yIdleOn", a11y_idle),
        ("A11yScroll100kOff", scroll),
        ("A11yScroll100kOn", scroll),
        ("List10k", scroll),
        ("Retained10k", retained),
        ("Wires1000", wires),
    ] {
        if wanted(id) {
            reports.push(workload(id));
        }
    }
}

fn page_source(folded: bool) -> String {
    let mut source = String::from("@fret(1)\n");
    if !folded {
        source.push_str(
            "extern readonly chrome_width: Number = \"chrome_width\"\nextern readonly chrome_fill: Color = \"chrome_fill\"\n",
        );
    }
    for index in 0..PAGE_CARDS {
        writeln!(
            source,
            "extern readonly label_{index}: String = \"label_{index}\""
        )
        .unwrap();
    }
    source.push_str(
        r#"export component Main() {
    grid(
        w: 960px,
        h: 768px,
        gap: 4px,
        cols: [232px, 232px, 232px, 232px],
        rows: [44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px, 44px],
    ) {
"#,
    );
    let width = if folded {
        "232px"
    } else {
        "chrome_width * 1px"
    };
    let fill = if folded { "#23324b" } else { "chrome_fill" };
    for index in 0..PAGE_CARDS {
        writeln!(
            source,
            r#"        col(key: "card-{index}", w: {width}, h: 44px, bg: {fill}) {{
            text(label_{index}, font_size: 12px, color: #ffffff)
            frame(w: 44px, h: 3px, bg: #e77c95)
        }}"#
        )
        .unwrap();
    }
    source.push_str("    }\n}\n");
    source
}

pub(super) fn emit_fretb(directory: &Path) {
    let bytes = compile_fretb(&page_source(true));
    std::fs::write(directory.join("page.fretb"), bytes).expect("write benchmark shipping asset");
    std::fs::write(directory.join("font.ttf"), ttf_noto_sans::REGULAR)
        .expect("write benchmark font asset");
}

fn page_switch(id: &'static str) -> Report {
    let folded = id == "FixedFoldCold";
    let bytes = compile_fretb(&page_source(folded));
    let bundle = FretBundle::from_fretb(&bytes, &MountProfile::default()).unwrap();
    let mut retained = 0;
    let mut drawn = 0;
    let scope = if folded {
        "ABI v1 .fretb page with literal-folded card width/fill. Fresh tree, mount, DataStore path linking, first Taffy layout, Parley shaping and DrawList"
    } else {
        "ABI v1 .fretb page with read-only card width/fill and 64 host-bound labels. Fresh tree, mount, DataStore path linking, first Taffy layout, Parley shaping and DrawList"
    };
    let report = sample(id, scope, |_| {
        let mut store = DataStore::new();
        let mut output = FrameOutput::default();
        let mut tree = UiTree::new();
        let mut extern_paths = Vec::with_capacity(PAGE_CARDS + 2);
        if !folded {
            let width_path = store.path("chrome_width");
            assert!(store.set(width_path, f64::from(CARD_SIZE[0]).into()));
            extern_paths.push(width_path);
            let fill_path = store.path("chrome_fill");
            assert!(store.set(fill_path, fill().into()));
            extern_paths.push(fill_path);
        }
        for index in 0..PAGE_CARDS {
            let path = store.path(&format!("label_{index}"));
            assert!(store.set(path, page_label(index).into()));
            extern_paths.push(path);
        }
        let mut root = None;
        let measurement = measure(|| {
            let mount = bundle
                .mount(
                    "Main",
                    &mut tree,
                    &mut store,
                    BundleMountOptions {
                        extern_paths: &extern_paths,
                        ..Default::default()
                    },
                )
                .unwrap();
            let page = mount.root();
            output.extract(&mut tree, page, VIEWPORT);
            root = Some(mount);
            None
        });
        let root = root.unwrap().root();
        let grid = tree.children(root)[0];
        retained = tree.len();
        drawn = output.list.glyphs().len();
        assert_eq!(retained, 2 + PAGE_CARDS * 3);
        assert_eq!(tree.children(grid).len(), PAGE_CARDS);
        assert!(drawn >= PAGE_CARDS * 20);
        for (index, &card) in tree.children(grid).iter().enumerate() {
            let bounds = tree.bounds(card).unwrap();
            assert_eq!([bounds.width, bounds.height], CARD_SIZE);
            assert_eq!(
                [bounds.x, bounds.y],
                [(index % 4) as f32 * 236.0, (index / 4) as f32 * 48.0]
            );
            assert_eq!(tree.style(card).unwrap().background, fill());
        }
        measurement
    });
    report.with_details(
        json!({"archive_bytes": bytes.len(), "retained_nodes": retained, "glyph_instances": drawn}),
    )
}

fn scalar(id: &'static str) -> Report {
    const CHANNELS: usize = 32;
    let mut source = String::from("@fret(1)\n");
    for channel in 0..CHANNELS {
        writeln!(
            source,
            "extern readonly channel_{channel}: Number = \"channel_{channel}\""
        )
        .unwrap();
    }
    source.push_str("export component Main() {\n    col {\n");
    for channel in 0..CHANNELS {
        writeln!(
            source,
            "        frame(w: channel_{channel} * 1px, h: 12px, bg: #23324b)"
        )
        .unwrap();
    }
    source.push_str("    }\n}\n");
    let program = compile(&source, &[]);
    let mut store = DataStore::new();
    let paths: [_; CHANNELS] = std::array::from_fn(|channel| {
        let key = store.key::<f64>(&format!("channel_{channel}"));
        assert!(store.set_typed(key, 32.0));
        key
    });
    let mut tree = UiTree::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mount.root();
    let bars = tree.children(tree.children(root)[0]).to_vec();
    let publish = |tree: &mut UiTree, store: &mut DataStore, mount: &mut MountedBlueprint| {
        if id == "ScalarDirect" {
            store.publish_frame(tree, [mount])
        } else {
            store.publish_mounts_with(tree, [mount], None, true, &mut ())
        }
        .expect("publish identical scalar frame")
    };
    let mut output = FrameOutput::default();
    let mut pacer = FramePacer::new(240);
    let report = sample(
        id,
        if id == "ScalarDirect" {
            "32 changed host scalar widths, eligible trusted DataStore::publish_frame direct publication. Layout and extraction outside the staging sample"
        } else {
            "Same 32 changed widths, forced two-phase DataStore::publish_mounts_with using the unit controller. Layout and extraction outside the staging sample"
        },
        |index| {
            let deadline = pacer.start_frame(index);
            let base = 64 + index % 128;
            let measurement = measure(|| {
                for (channel, &path) in paths.iter().enumerate() {
                    assert!(store.set_typed(path, (base + channel) as f64));
                }
                let batch = publish(&mut tree, &mut store, &mut mount);
                assert!(batch.actions.is_empty());
                None
            });
            output.extract(&mut tree, root, VIEWPORT);
            pacer.finish_frame(deadline);
            for (channel, &node) in bars.iter().enumerate() {
                assert_eq!(tree.bounds(node).unwrap().width, (base + channel) as f32);
            }
            measurement
        },
    );
    report.with_details(pacer.receipt())
}

struct Prompts;

impl Localizer for Prompts {
    fn revision(&self) -> u64 {
        1
    }
    fn locale(&self) -> &str {
        "en-US"
    }
    fn direction(&self) -> Direction {
        Direction::Ltr
    }
    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }
    fn format_inline(
        &self,
        request: &L10nRequest<'_>,
        names: &[smol_str::SmolStr],
        out: &mut Vec<LocalizedPart>,
    ) -> bool {
        assert_eq!(request.key, "hud-use");
        assert_eq!(names, ["key"]);
        out.extend([
            LocalizedPart::Text("Hold ".into()),
            LocalizedPart::Inline("key".into()),
            LocalizedPart::Text(" to cast".into()),
        ]);
        true
    }
    fn input_prompt(&self, action: &str, _: &str, _: bool) -> Option<InputPrompt> {
        assert_eq!(action, "hud.cast");
        Some(InputPrompt {
            width: 18.0,
            height: 12.0,
            alt: "Space".into(),
        })
    }
}

fn a11y_idle(id: &'static str) -> Report {
    let enabled = id.ends_with("On");
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'a11y_idle'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[i18n]\ncanonical = 'locales/en-US.ftl'\n",
    );
    fs.insert_text(
        "locales/en-US.ftl",
        "hud-use = Hold <span data-l10n-name=\"key\"/> to cast\n",
    );
    fs.insert_text(
        "src/main.fret",
        r#"@fret(1)
action cast() = "hud.cast"
export component Main() {
    col {
        frame(key: "indicator", w: 32px, h: 16px, bg: #23324b)
        rich_text(t("hud-use", inline: { key: input_prompt(cast) }), key: "prompt", color: #fff)
    }
}
"#,
    );
    let bundle = FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(Prompts)));
    let mount = bundle
        .mount("Main", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let root = mount.root();
    let indicator = tree.find_by_key(root, "indicator").unwrap();
    let prompt = tree.find_by_key(root, "prompt").unwrap();
    let NodeKind::RichText(rich) = tree.kind(prompt).unwrap() else {
        panic!("missing rich prompt")
    };
    assert_eq!(rich.text.matches('\u{fffc}').count(), 1);
    assert_eq!(rich.inline_boxes.len(), 1);
    let slot = rich.inline_boxes[0].id;
    assert!(tree.set_rich_token_visual(
        prompt,
        slot,
        RichTokenVisual::Keycap {
            caption: "Sp".into(),
            fill: fill(),
            ink: Color::WHITE,
        }
    ));
    let mut output = FrameOutput::default();
    output.extract(&mut tree, root, VIEWPORT);
    let mut bridge = Accessibility::default();
    assert_eq!(output.text.inline_boxes(&tree, prompt).count(), 1);
    bridge.set_active(enabled);
    let mut consumer = Consumer::default();
    bridge.update_if_active(&tree, root, &mut output.text, TARGET, |produce| {
        consumer.apply(produce())
    });
    if enabled {
        let id = bridge.published_id(prompt).unwrap();
        let node = consumer
            .tree
            .as_ref()
            .unwrap()
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap();
        assert_eq!(node.data().value(), Some("Hold Space to cast"));
        check_prompt_descendants(node);
    } else {
        assert!(consumer.tree.is_none());
    }
    let initial_updates = consumer.updates;
    let report = sample(
        id,
        "Steady paint-only indicator change, cached layout, DrawList and Accessibility::update_if_active. Localized shaped InlineBox and connected AccessKit consumer verified before sampling",
        |index| {
            measure(|| {
                paint_fill(&mut tree, indicator, index);
                output.extract(&mut tree, root, VIEWPORT);
                bridge.update_if_active(&tree, root, &mut output.text, TARGET, |produce| {
                    consumer.apply(produce())
                });
                None
            })
        },
    );
    assert_eq!(consumer.updates, initial_updates);
    report.with_details(json!({"accesskit_active": enabled, "initial_updates": initial_updates, "sampled_updates": 0, "inline_boxes": 1, "accessible_text": enabled.then_some("Hold Space to cast")}))
}

fn check_prompt_descendants(node: accesskit_consumer::NodeRef<'_>) {
    for value in [node.data().value(), node.data().label()]
        .into_iter()
        .flatten()
    {
        assert!(!value.contains(['\u{fffc}', '\u{2060}']));
    }
    for child in node.children() {
        check_prompt_descendants(child);
    }
}

fn scroll(id: &'static str) -> Report {
    let enabled = id.ends_with("On");
    let rows = if id == "List10k" { 10_000 } else { 100_000 };
    let mut view = WindowedList::new(rows, VIEWPORT);
    let mut output = FrameOutput::default();
    output.extract(&mut view.tree, view.root, VIEWPORT);
    let limit = f64::from(view.tree.scroll_limit(view.viewport)[1]);
    assert_eq!(
        limit,
        f64::from(rows as f32 * ROW_HEIGHT - VIEWPORT[1] as f32)
    );
    let mut bridge = Accessibility::default();
    bridge.set_active(enabled);
    let mut consumer = Consumer::default();
    let mut staged = None;
    let mut sync_peak = Duration::ZERO;
    let report = sample(
        id,
        "29 px steps through a 960 × 768 viewport, 24 px labels. Sparse @virtual publication, first-visible row validation, layout, CPU DrawList and gated AccessKit scheduling/consumer",
        |index| {
            let mut sync = Duration::ZERO;
            let measurement = measure(|| {
                let offset = scroll_offset(index, SCROLL_STEP, limit) as f32;
                assert!(view.tree.set_scroll_offset(view.viewport, [0.0, offset]));
                view.update_window(VIEWPORT[1]);
                output.extract(&mut view.tree, view.root, VIEWPORT);
                let start = Instant::now();
                if enabled && staged.as_ref() != Some(&view.visible) {
                    bridge.set_virtual_viewport(
                        &view.tree,
                        VirtualViewport {
                            container: view.viewport,
                            total_count: rows,
                            visible: view.visible.clone(),
                            fixed_nodes: &[],
                            a11y_focused_item: None,
                        },
                        |row| {
                            Some(VirtualItem {
                                key: row.to_string().into(),
                                node: view.row_at(row),
                            })
                        },
                    );
                    staged = Some(view.visible.clone());
                }
                for update in bridge.update_with_dt(
                    &view.tree,
                    view.root,
                    &mut output.text,
                    TARGET,
                    A11yFrame {
                        scrolling: true,
                        dt: Duration::from_secs_f64(1.0 / 144.0),
                        ..Default::default()
                    },
                ) {
                    consumer.apply(update);
                }
                sync = start.elapsed();
                None
            });
            if index >= warmup() {
                sync_peak = sync_peak.max(sync);
            } else if index + 1 == warmup() {
                consumer.updates = 0;
                consumer.peak_nodes = 0;
            }
            view.check_visible(&output);
            measurement
        },
    );
    if enabled && fret_bench::samples() >= 15 {
        assert!(consumer.updates > 0);
    }
    assert_eq!(consumer.tree.is_some(), enabled);
    assert!(consumer.peak_nodes < 500);
    let updates = consumer.updates;
    let peak_nodes = consumer.peak_nodes;
    for update in bridge.update_with_dt(
        &view.tree,
        view.root,
        &mut output.text,
        TARGET,
        A11yFrame::default(),
    ) {
        consumer.apply(update);
    }
    report.with_details(json!({"model_rows": rows, "retained_nodes": view.retained_nodes(), "accesskit_active": enabled,
        "sampled_updates": updates, "settle_updates": consumer.updates - updates, "update_nodes_max": peak_nodes, "a11y_sync_max_ms": sync_peak.as_secs_f64() * 1000.0, "injected_hz": 144}))
}

fn paint_fill(tree: &mut UiTree, node: fret_core::NodeId, index: usize) {
    let fill = if index.is_multiple_of(2) {
        Color::WHITE
    } else {
        fill()
    };
    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("bg", &UiValue::Color(fill))
    );
}

fn retained(id: &'static str) -> Report {
    let mut tree = None;
    let allocated = allocation_counter::measure(|| {
        let mut scene = UiTree::new();
        let (root, last) = retained_grid(&mut scene);
        tree = Some((scene, root, last));
    });
    let (mut tree, root, last) = tree.unwrap();
    let layout = allocation_counter::measure(|| {
        tree.layout(fret_core::layout::LayoutPass::new(
            fret_core::layout::ViewportMetrics::new([960.0, 768.0]),
        ));
        tree.clear_dirty();
    });
    assert_eq!(tree.len(), 10_000);
    let mut output = FrameOutput::default();
    sample(id, "One fill change across a 10,000-node retained grid, Taffy and CPU DrawList. Net live tree heap before and after first layout excludes text, renderer, and fixtures", |index| {
        measure(|| {
            paint_fill(&mut tree, last, index);
            output.extract(&mut tree, root, VIEWPORT);
            assert_eq!(output.list.commands().len(), 9_900);
            None
        })
    }).with_details(json!({"retained_nodes": 10_000, "tree_pre_layout_heap_bytes": allocated.bytes_current, "tree_post_layout_heap_bytes": allocated.bytes_current + layout.bytes_current}))
}

fn wires(id: &'static str) -> Report {
    let mut mesh = StrokeMesh::new();
    sample(id, "Generate and CPU tessellate 1,000 moving cubic 2 px strokes with fret-canvas, without GPU upload", |index| {
        measure(|| {
            mesh.clear();
            for wire in 0..WIRE_COUNT {
                let [start, control_a, control_b, end] = wire_points(wire, index);
                let mut path = PathBuilder::new();
                path.move_to(start).cubic_to(control_a, control_b, end);
                assert!(mesh.append_path(&path.build(), StrokeOptions { width: 2.0, ..Default::default() }, 1.0, 0.25, None));
            }
            assert!(mesh.indices.len() >= WIRE_COUNT * 6);
            black_box(&mesh);
            None::<Gpu>
        })
    }).with_details(json!({"wires": WIRE_COUNT, "vertices": mesh.vertices.len(), "indices": mesh.indices.len()}))
}
