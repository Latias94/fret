#![cfg(all(feature = "surface-audit", feature = "cpu-golden"))]

use std::time::Duration;

use fret_core::{InputEvent, PointerButton, PointerId, layout::ViewportMetrics};
use fret_data::{DataStore, MountId, UiBlueprint, UiValue, parse_blueprint, patch::MountOptions};
use fret_test::{
    FretTester,
    matrix::{
        StepError,
        pages::{PageOp, PageOracle, run_page_oracles, shrink_page_failure},
    },
};
use fret_tooling::stories::StoryFixture;

use crate::package_fixtures::fixture as load;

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

import { light } from "@fret_ui/app/themes/light.fret"

import { Gallery } from "@fret_ui/app/gallery.fret"

export component Main() {
    Gallery()
}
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
                    ("grid_height", 400.0.into()),
                    ("grid_zoom", 88_i64.into()),
                    ("asset_kind", 1_i64.into()),
                    ("context_open", false.into()),
                    (
                        "context_point",
                        UiValue::List([0.0.into(), 0.0.into()].into()),
                    ),
                    ("status", "Scene ready".into()),
                    ("selection_label", "No selection".into()),
                ] {
                    set(&mut store, &format!("editor.{name}"), value);
                }
                mount(&editor, "EditorWorkspace", store)
            };
            run_page_oracles(open_editor).unwrap_or_else(|error| {
                let ui = open_editor().unwrap();
                let message = error.to_string();
                for id in ui
                    .tree
                    .node_ids()
                    .filter(|id| message.contains(&format!("{id:?}")))
                {
                    for id in std::iter::successors(Some(id), |&id| ui.tree.parent(id)) {
                        eprintln!(
                            "diagnostic page {id:?}: {:?} {:?} {:?}",
                            ui.tree.key(id),
                            ui.tree.kind(id),
                            ui.mounted().unwrap().part(id)
                        );
                    }
                }
                panic!("Editor: {error}")
            })
        });

        let section_handles: Vec<_> = [("workspace", 1_u64), ("craft", 2), ("data", 3)]
            .into_iter()
            .map(|(section, key)| {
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
                        let mut ui = mount(gallery, "Main", store)?;
                        let toolbar = crate::package_fixtures::part(&ui, "toolbar");
                        let mounted = ui.mounted().unwrap();
                        let id = mounted
                            .local_path(mounted.instance(toolbar).unwrap(), "section")
                            .expect("gallery section state");
                        assert!(ui.store.commit_local_value(id, key.into()).is_some());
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

export component Main() {
    col(w: 160px, h: 80px) {
        button(a11y_label: "Reveal", w: 80px, h: 30px) {
            on click => set revealed = true
        }
        if (revealed) {
            button(w: 80px, h: 30px) {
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

skin MotionSkin {
    box_shadow: { offset_y: 2px, blur: 3px, color: #0007 }
    backdrop_blur: 1px
    @transition(prop: .box_shadow, duration: 120ms, curve: .linear)
    when .hover { box_shadow: { offset_y: 6px, blur: 10px, color: #000a }; backdrop_blur: 4px }
}

export component Main() {
    state first: String = "a"
    state second: String = "b"
    col(w: 100vw, h: 100vh, bg: #24304a) {
        scroll_view(key: "outer", axis: .y, w: 260px, h: 170px) {
            col(w: 100%, h: 430px) {
                scroll_view(key: "inner", axis: .y, w: 200px, h: 90px) {
                    text("Scroll inside", w: 180px, h: 210px)
                }
                scroll_view(key: "zero", axis: .y, overscroll: .contain, w: 200px, h: 50px) {
                    text("No overflow", h: 24px)
                }
            }
        }
        frame(key: "auto", w: 100vw, h: 36px) {
            frame(w: 320px, h: 20px, bg: #bd905d)
        }
        text_input(key: "first", w: 250px, h: 28px, selection_color: #f83380, value <=> first using .change)
        text_input(key: "second", w: 250px, h: 28px, selection_color: #f83380, value <=> second using .change)
        frame(key: "motion", w: 200px, h: 40px, bg: #590a4070, hit: .opaque, skin: MotionSkin)
        text("一 二 三 四 五 六 七 八 九 十 🦀 🐎 🐹 😀", h: 24px)
        dialog() {
            button(w: 140px, h: 32px, a11y_label: "Inspect") as part trigger
            col(w: 200px, h: 110px, role: .dialog, a11y_label: "Inspector") as part content {
                button(w: 140px, h: 32px, a11y_label: "Apply", autofocus: true)
                button(w: 140px, h: 32px, a11y_label: "Close") as part close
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
        let inner = ui.tree.find_by_key(ui.root(), "inner").unwrap();
        ui.tree
            .node_mut(inner)
            .unwrap()
            .edit_style(|style| style.scroll_mode = fret_core::layout::ScrollMode::Reserve)
            .unwrap();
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
