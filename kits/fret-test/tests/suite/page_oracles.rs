#![cfg(all(feature = "surface-audit", feature = "cpu-golden"))]

use std::{fs, path::Path, sync::Arc, time::Duration};

use fret_core::{InputEvent, PointerButton, PointerId, layout::ViewportMetrics};
use fret_data::{
    DataStore, MountId, UiBlueprint, UiValue,
    asset::{
        AssetBytes, AssetProvider, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    },
    parse_blueprint,
    patch::MountOptions,
};
use fret_test::{
    FretTester,
    matrix::{
        StepError,
        pages::{PageOp, PageOracle, run_page_oracles, shrink_page_failure},
    },
};
use fret_tooling::stories::StoryFixture;

fn add_sources(assets: &mut MemoryAssetProvider, dir: &Path, prefix: &str) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let uri = format!("{prefix}/{}", name.to_str().unwrap());
        if entry.file_type().unwrap().is_dir() {
            add_sources(assets, &entry.path(), &uri);
        } else if entry.path().extension().is_some_and(|ext| ext == "fret") {
            assets
                .insert(
                    &uri,
                    AssetBytes::Shared(fs::read(entry.path()).unwrap().into()),
                )
                .unwrap();
        }
    }
}

fn load(source: &'static str) -> UiBlueprint {
    let packages = [
        ("@fret-ui/app", "fret-ui-app"),
        ("@fret-ui/studio", "fret-ui-studio"),
        ("@fret-ui/icons", "fret-ui-icons"),
        ("@fret-ui/stories", "stories"),
    ];
    let mut roots = PackageRoots::new();
    for (name, _) in packages {
        roots.insert(name).unwrap();
    }
    let mut assets = MemoryAssetProvider::new(roots);
    let registries = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registries");
    for (name, dir) in packages {
        add_sources(&mut assets, &registries.join(dir), name);
    }
    assets
        .insert("Story.fret", AssetBytes::Static(source.as_bytes()))
        .unwrap();
    let entry = assets.package_roots().resolve("Story.fret").unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &entry).unwrap() else {
        panic!("story imports are missing");
    };
    blueprint
}

fn set(store: &mut DataStore, name: &str, value: impl Into<UiValue>) {
    let path = store.path(name);
    let _ = store.set(path, value.into());
}

fn mount(
    blueprint: &UiBlueprint,
    template: &str,
    store: DataStore,
) -> Result<FretTester, StepError> {
    let mut ui = FretTester::mount_with_options(
        blueprint.clone(),
        template,
        (1100.0, 720.0),
        &fret_tooling::standard_tags(),
        store,
        MountOptions {
            namespace: Some(MountId("page-oracles".into())),
            ..MountOptions::default()
        },
    )?;
    register_text_fallbacks(&mut ui);
    Ok(ui)
}

fn register_text_fallbacks(ui: &mut FretTester) {
    let text = ui.text_cache();
    assert_eq!(
        text.register_font_bytes(include_bytes!("../../../../examples/NotoSansHebrew.ttf")),
        1
    );
    assert_eq!(
        text.register_font_bytes(include_bytes!(
            "../../../../crates/fret-wgpu/tests/fixtures/atlas_cjk.otf"
        )),
        1
    );
}

#[test]
fn real_gallery_pages_and_editor_run_the_full_page_oracles() {
    let gallery = load(
        r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/gallery.fret"
template Main { Gallery() }
"#,
    );
    let (gallery_pages, editor_coverage) = std::thread::scope(|scope| {
        let editor_handle = scope.spawn(|| {
            let editor = load(include_str!("../../../../examples/editor.fret"));
            let open_editor = || {
                let mut store = DataStore::new();
                for empty in [
                    "menus",
                    "palette_rows",
                    "workbench_tools",
                    "asset_path",
                    "grid_tiles",
                    "grid_selection",
                    "context_items",
                ] {
                    set(
                        &mut store,
                        &format!("editor.{empty}"),
                        Vec::<UiValue>::new(),
                    );
                }
                for (name, value) in [
                    ("palette_open", false.into()),
                    ("palette_query", "".into()),
                    ("grid_height", 400_i64.into()),
                    ("grid_zoom", 88_i64.into()),
                    ("asset_kind", 1_i64.into()),
                    ("context_open", false.into()),
                    ("context_point", UiValue::Vec2([0.0; 2])),
                    ("status", "Scene ready".into()),
                    ("selection_label", "No selection".into()),
                ] {
                    set(&mut store, &format!("editor.{name}"), value);
                }
                mount(&editor, "EditorWorkspace", store)
            };
            run_page_oracles(open_editor).unwrap_or_else(|error| panic!("Editor: {error}"))
        });

        let section_handles: Vec<_> = ["workspace", "craft", "data"]
            .into_iter()
            .map(|section| {
                let gallery = &gallery;
                scope.spawn(move || {
                    run_page_oracles(|| {
                        let mut store = DataStore::new();
                        for fixture in [
                            StoryFixture::AppWorkspace,
                            StoryFixture::AppCraft,
                            StoryFixture::AppCollections,
                        ] {
                            fixture.seed(&mut store);
                        }
                        let sections = [
                            ("workspace", "Workspace & Settings"),
                            ("craft", "Craft & Overlays"),
                            ("data", "Data & Collections"),
                        ]
                        .map(|(id, label)| {
                            UiValue::Object(Arc::new(
                                [("id".into(), id.into()), ("label".into(), label.into())].into(),
                            ))
                        });
                        set(&mut store, "gallery.sections", Vec::from(sections));
                        let mut ui = mount(gallery, "Main", store)?;
                        let toolbar = ui.tree.find_by_key(ui.root(), "gallery_toolbar").unwrap();
                        let id = ui
                            .mounted()
                            .unwrap()
                            .module_local_path(&ui.store, toolbar, "gallery_tab")
                            .expect("gallery section state");
                        let _ = ui.store.set(id, section.into());
                        Ok(ui)
                    })
                    .unwrap_or_else(|error| panic!("Gallery {section}: {error}"))
                })
            })
            .collect();

        let tested: Vec<_> = section_handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect();
        (tested, editor_handle.join().unwrap())
    });

    for page in [gallery_pages, editor_coverage] {
        assert!(
            page.iter()
                .any(|item| item.oracle == PageOracle::PaintDamage && item.probes > 1)
        );
        assert!(
            page.iter()
                .any(|item| item.oracle == PageOracle::WindowBlur && item.probes > 0)
        );
    }
}

#[test]
fn shrinking_retains_the_input_that_introduces_an_unlabelled_control() {
    let source = r#"@fret(1)
state revealed: Bool = false
template Main {
    col {
        width: 160px; height: 80px
        button {
            label: "Reveal"; width: 80px; height: 30px
            on click => set revealed = true
        }
        if (revealed) {
            button {
                width: 80px; height: 30px
                on click => set revealed = false
            }
        }
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let mount = || {
        Ok(FretTester::mount(
            blueprint.clone(),
            "Main",
            (160.0, 80.0),
            fret_base::CONTROL_TAGS,
        )?)
    };
    let press = PageOp::Input(InputEvent::PointerDown {
        id: PointerId::Mouse,
        point: [20.0, 15.0],
        button: PointerButton::Primary,
    });
    let release = PageOp::Input(InputEvent::PointerUp {
        id: PointerId::Mouse,
        point: [20.0, 15.0],
        button: PointerButton::Primary,
    });
    let sequence = [
        PageOp::Resize(ViewportMetrics::new([160.0, 81.0])),
        press.clone(),
        PageOp::Frame(Duration::from_millis(7)),
        release.clone(),
        PageOp::Frame(Duration::from_millis(113)),
    ];
    let (failure, minimized) = shrink_page_failure(mount, &sequence).unwrap().unwrap();
    assert!(matches!(
        failure,
        StepError::Oracle {
            name: "page-semantics",
            ..
        }
    ));
    assert_eq!(minimized, [press, release]);
}

const EDGE_CASES: &str = r##"@fret(1)
style (.motion) {
    box-shadow: "0 2px 3px #0007"
    backdrop-blur: 1px
    @transition(shadow-blur, 120ms, "linear")
}
style (.motion:hover) {
    box-shadow: "0 6px 10px #000a"
    backdrop-blur: 4px
}
template Main {
    col {
        width: 100vw; height: 100vh; bg: #24304a
        scroll_view {
            key: "outer"; scroll-axis: "vertical"
            width: 260px; height: 170px; flex-shrink: 0
            col {
                width: 100%; height: 430px; flex-shrink: 0
                scroll_view {
                    key: "inner"; scroll-axis: "vertical"; scroll-mode: "reserve"
                    width: 200px; height: 90px; flex-shrink: 0
                    text { value: "Scroll inside"; width: 180px; height: 210px; flex-shrink: 0 }
                }
                scroll_view {
                    key: "zero"; scroll-axis: "vertical"; overscroll-behavior: "contain"
                    width: 200px; height: 50px; flex-shrink: 0
                    text { value: "No overflow"; height: 24px }
                }
            }
        }
        box {
            key: "auto"; width: 100vw; height: 36px; flex-shrink: 0
            box { width: 320px; height: 20px; flex-shrink: 0; bg: #bd905d }
        }
        text_input { key: "first"; width: 250px; height: 28px; selection-color: #f83380; value: "a" }
        text_input { key: "second"; width: 250px; height: 28px; selection-color: #f83380; value: "b" }
        box { key: "motion"; class: "motion"; width: 200px; height: 40px; bg: #590a4070; interactive: true }
        text { value: "一 二 三 四 五 六 七 八 九 十 🦀 🐎 🐹 😀"; height: 24px }
        dialog {
            button @part(trigger) { width: 140px; height: 32px; label: "Inspect" }
            col @part(content) {
                width: 200px; height: 110px; role: "dialog"; aria-label: "Inspector"
                button { width: 140px; height: 32px; label: "Apply"; autofocus: true }
                button @part(close) { width: 140px; height: 32px; label: "Close" }
            }
        }
    }
}
"##;

#[test]
fn each_page_oracle_exercises_a_matching_edge_case() {
    let blueprint = parse_blueprint(EDGE_CASES).unwrap();
    let coverage = run_page_oracles(|| {
        let mut ui = FretTester::mount(
            blueprint.clone(),
            "Main",
            (320.0, 400.0),
            fret_base::CONTROL_TAGS,
        )?;
        register_text_fallbacks(&mut ui);
        let auto = ui.tree.find_by_key(ui.root(), "auto").unwrap();
        ui.tree
            .node_mut(auto)
            .unwrap()
            .edit_style(|style| style.overflow_x = fret_core::layout::Overflow::Auto)
            .unwrap();
        Ok(ui)
    })
    .unwrap();
    assert_eq!(coverage.len(), 8);
    for item in coverage {
        assert!(item.probes > 0, "zero probes for {:?}", item.oracle);
    }
}

#[test]
fn mixed_direction_editor_paints_discontinuous_selection_and_moves_visually() {
    use fret_core::{KeyCode, KeyStroke, Modifiers, NavDirection, text::Affinity};
    use fret_render::{Color, DrawCmd};

    let mut ui = FretTester::mount(
        parse_blueprint(EDGE_CASES).unwrap(),
        "Main",
        (320.0, 400.0),
        fret_base::CONTROL_TAGS,
    )
    .unwrap();
    register_text_fallbacks(&mut ui);
    ui.pump(Duration::ZERO).unwrap();
    let id = ui.tree.find_by_key(ui.root(), "first").unwrap();
    assert!(ui.tree.set_focus_in(ui.root(), id));
    assert!(
        ui.tree
            .set_semantic_text_value(ui.root(), id, "a\u{301}b אבג z")
    );
    ui.pump(Duration::ZERO).unwrap();
    let selection_color = Color::from_srgb8(248, 51, 128, 255);
    for ends in [[2, 6], [6, 2]] {
        assert!(ui.tree.set_text_selection_utf16(id, ends));
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.tree.copy_selection(ui.root()), Some("b אב"));
        let mut selected = ui
            .draw_list()
            .commands()
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCmd::SdfQuad { bounds, fill, .. } if *fill == selection_color => Some(*bounds),
                _ => None,
            })
            .collect::<Vec<_>>();
        selected.sort_unstable_by(|a, b| a.x.total_cmp(&b.x));
        assert!(
            selected
                .windows(2)
                .any(|pair| pair[0].x + pair[0].width < pair[1].x),
            "{selected:?}"
        );
    }

    assert!(
        ui.tree
            .set_visual_text_selection_utf16(id, [(5, Affinity::Downstream); 2])
    );
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Arrow(NavDirection::Right),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    });
    assert_eq!(ui.tree.text_edit(id).unwrap().caret_utf16(), 4);
    assert_eq!(ui.tree.copy_selection(ui.root()), Some("א"));
}
