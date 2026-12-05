use std::{path::Path, sync::Arc, time::Duration};

use fret_core::{NodeId, layout::Direction, text::Blob};
use fret_data::{DataStore, parse_blueprint};
use fret_render::Rect;
use fret_test::{FretTester, golden::CpuGoldenRenderer};

#[cfg(feature = "registry-goldens")]
#[path = "pixel_goldens/gpu.rs"]
mod gpu;

const INTER: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/InterVariable.ttf");
const MONO: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/JetBrainsMonoVariable.ttf");
const CJK: &[u8] = include_bytes!("../../../crates/fret-wgpu/tests/fixtures/atlas_cjk.otf");

fn fixture(
    source: &str,
    viewport: [u32; 2],
    dpi: f32,
    locale: &str,
    direction: Direction,
) -> FretTester {
    let mut store = DataStore::new();
    store.set_system_locale(Some(locale), direction);
    let heading = store.path("heading");
    let _ = store.set(heading, "A measured title wraps".into());
    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).unwrap(),
        "Scene",
        (viewport[0] as f32, viewport[1] as f32),
        &[],
        store,
    )
    .unwrap();
    ui.text_cache().font_collection_mut().clear();
    for bytes in [INTER, MONO, CJK] {
        assert_eq!(
            ui.text_cache()
                .register_font_blob(Blob::new(Arc::new(bytes))),
            1
        );
    }
    ui.set_scale_factor(dpi).unwrap();
    ui.set_screen_overlay(true);
    ui
}

fn golden(name: &str, ui: &mut FretTester) {
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        ui.draw_list().glyphs().iter().all(|glyph| {
            glyph.key.glyph_id != 0
                && ui
                    .glyph_font(glyph.key.font_id)
                    .is_some_and(|font| [INTER, MONO, CJK].contains(&font.face.data.as_ref()))
        }),
        "{name} used a missing or unpinned glyph"
    );
    let image = CpuGoldenRenderer::default().capture(ui).unwrap();
    image
        .assert_golden(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/goldens/cpu/{name}.png")),
        )
        .unwrap();
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).unwrap()
}

fn bounds(ui: &FretTester, key: &str) -> Rect {
    ui.tree.visual_bounds(keyed(ui, key)).unwrap()
}

#[test]
fn cpu_rtl_grid() {
    let mut ui = fixture(
        r#"
        @fret(1)

        template Scene {
            box {
                width: 172px
                height: 90px
                bg: #1b1f36
                padding: 6px
                direction: "rtl"
                display: "grid"
                gap: 4px
                grid-template-columns: "36px 1fr 28px"
                grid-template-rows: "24px 1fr"
                box &first {
                    key: "first"
                    grid-column: 1
                    grid-row: 1
                    bg: #73b8ff
                }
                box &last {
                    key: "last"
                    grid-column: 3
                    grid-row: 1
                    bg: #ffb759
                }
                box &span {
                    key: "span"
                    grid-column: "1 / span 2"
                    grid-row: 2
                    bg: #60c393
                }
                box {
                    grid-column: 3
                    grid-row: 2
                    bg: #de7c91
                }
            }
        }
        "#,
        [172, 90],
        1.0,
        "ar",
        Direction::Rtl,
    );
    golden("rtl-grid", &mut ui);
    assert!(bounds(&ui, "first").x > bounds(&ui, "last").x);
    assert!(bounds(&ui, "span").width > bounds(&ui, "first").width);
}

#[test]
fn cpu_nested_percentages_and_intrinsic_text() {
    let mut ui = fixture(
        r#"
        @fret(1)

        template Scene {
            box {
                width: 192px
                height: 106px
                bg: #151c2f
                align-items: "start"
                padding: 8px
                box &outer {
                    key: "outer"
                    width: 75%
                    padding: 8px
                    bg: #28516b
                    align-items: "start"
                    box &inner {
                        key: "inner"
                        width: 60%
                        padding: 4px
                        bg: #539fa2
                        align-items: "start"
                        text &title {
                            key: "title"
                            text: heading
                            font-family: "Inter"
                            font-size: 14px
                            color: #111b2b
                        }
                    }
                }
            }
        }
        "#,
        [192, 106],
        1.25,
        "en-US",
        Direction::Ltr,
    );
    golden("nested-percentages", &mut ui);
    let title = bounds(&ui, "title");
    let inner = bounds(&ui, "inner");
    assert!((inner.width - (bounds(&ui, "outer").width - 16.0) * 0.6).abs() < 0.01);
    assert!(title.height > 28.0 && inner.height > title.height);
}

#[test]
fn cpu_mixed_font_baselines() {
    let mut ui = fixture(
        r#"
        @fret(1)

        template Scene {
            box {
                width: 176px
                height: 72px
                bg: #1b1e2b
                flex-direction: "row"
                align-items: "baseline"
                gap: 7px
                padding: 8px
                text &sans {
                    key: "sans"
                    value: "Aa"
                    font-family: "Inter"
                    font-size: 32px
                    color: #f7af80
                    bg: #34243c
                }
                text &mono {
                    key: "mono"
                    value: "001"
                    font-family: "JetBrains Mono"
                    font-size: 18px
                    color: #94dfb8
                    bg: #16434d
                }
                text {
                    value: "Hz"
                    font-family: "Inter"
                    font-size: 12px
                    color: #c2ddfa
                    bg: #32456c
                }
            }
        }
        "#,
        [176, 72],
        1.0,
        "en-US",
        Direction::Ltr,
    );
    golden("mixed-baselines", &mut ui);
    let glyphs = ui.draw_list().glyphs();
    assert_eq!(glyphs.len(), 7);
    assert_ne!(glyphs[0].key.font_id, glyphs[2].key.font_id);
    assert!((glyphs[0].y - glyphs[2].y).abs() <= 1.0);
    assert!(bounds(&ui, "mono").y > bounds(&ui, "sans").y);
}

#[test]
fn cpu_chinese_and_vietnamese_line_breaks() {
    // The CJK atlas fixture covers these Han characters. Inter includes Vietnamese.
    for (name, locale, family, text) in [
        (
            "chinese-wrap",
            "zh-Hans",
            "Fret Atlas CJK",
            "一丁七三上下不与丑且世丘",
        ),
        (
            "vietnamese-wrap",
            "vi-VN",
            "Inter",
            "Tiếng Việt có dấu và xuống dòng",
        ),
    ] {
        let source = format!(
            r#"
            @fret(1)

            template Scene {{
                box {{
                    width: 142px
                    height: 106px
                    gap: 6px
                    padding: 8px
                    bg: #1b2c3e
                    align-items: "start"
                    text &paragraph {{
                        value: "{text}"
                        width: 94px
                        font-family: "{family}"
                        font-size: 17px
                        bg: #354b61
                        color: #fff2ce
                    }}
                }}
            }}
            "#
        );
        let mut ui = fixture(&source, [142, 106], 1.0, locale, Direction::Ltr);
        golden(name, &mut ui);
        let glyphs = ui.draw_list().glyphs();
        let (first, last) = (glyphs.first().unwrap(), glyphs.last().unwrap());
        assert!(
            last.y - first.y > 17.0,
            "{name} must wrap onto multiple lines"
        );
        let expected_bytes = if locale == "zh-Hans" { CJK } else { INTER };
        assert!(glyphs.iter().all(|glyph| {
            ui.glyph_font(glyph.key.font_id).unwrap().face.data.as_ref() == expected_bytes
        }));
    }
}

#[test]
fn cpu_theme_and_surface_presentation() {
    let mut ui = fixture(
        r#"
        @fret(1)

        @tokens {
            canvas: #e8edf1
            panel: #feffff
            ink: #132842
        }
        theme dark {
            @tokens {
                canvas: #152338
                panel: #253e55
                ink: #f4e8cc
            }
        }
        template Scene {
            box {
                width: 148px
                height: 84px
                padding: 8px
                bg: $(canvas)
                box {
                    width: 132px
                    height: 58px
                    padding: 8px
                    radius: 8
                    bg: $(panel)
                    text {
                        value: "Surface"
                        font-family: "Inter"
                        font-size: 18px
                        color: $(ink)
                    }
                }
            }
        }
        "#,
        [148, 84],
        1.25,
        "en-US",
        Direction::Ltr,
    );
    golden("theme-light-overlay", &mut ui);
    ui.with_mount(|tree, store, _, mount| mount.set_themes(tree, store, ["dark".into()]).unwrap())
        .unwrap();
    ui.set_screen_overlay(false);
    golden("theme-dark-offscreen", &mut ui);
}
