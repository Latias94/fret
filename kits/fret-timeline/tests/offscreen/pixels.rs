#[path = "../support/mod.rs"]
mod support;

use std::{env, path::PathBuf};

use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::DamageRegion;
use fret_test::golden::{GoldenTolerance, RgbaImage, match_golden};
use support::{HEIGHT, NARROW, SplitScene, WIDE};

#[test]
fn split_pane_paints_the_shared_playhead_and_selected_keys_offscreen() {
    let artifact_dir = env::var_os("FRET_TIMELINE_ARTIFACT_DIR").map(PathBuf::from);
    let mut scene = SplitScene::new(WIDE);
    let mut renderer = CpuUiRenderer::new();
    renderer.set_threads(1);
    for (width, file) in [(WIDE, "timeline-wide.png"), (NARROW, "timeline-narrow.png")] {
        let [dope, curve] = scene.settle(width);
        let list = scene.extract();
        let mut bytes = vec![0; (width * HEIGHT * 4) as usize];
        let stats = renderer
            .render(
                &list,
                CpuTarget {
                    pixels: &mut bytes,
                    width,
                    height: HEIGHT,
                    stride: width as usize * 4,
                    format: CpuPixelFormat::Rgba8Srgb,
                    scale_factor: 1.0,
                },
                DamageRegion::FULL,
                scene.tester.text_cache(),
            )
            .unwrap();
        assert_eq!(
            stats.unsupported_commands + stats.unsupported_materials + stats.missing_glyphs,
            0
        );
        let image = RgbaImage::from_rgba8([width, HEIGHT], bytes).unwrap();
        let head = scene
            .timeline
            .time_axis()
            .time_to_screen(scene.timeline.playhead()) as u32;
        let mark = |x, y| image.pixel(x, y).unwrap();
        for y in [dope.y as u32 + 4, curve.y as u32 + 4] {
            assert!(
                (head - 1..=head + 1).any(|x| {
                    let [r, g, b, a] = mark(x, y);
                    r > 180 && g < 155 && b < 155 && a == 255
                }),
                "playhead at {head}, {y}"
            );
        }
        let [x, y] = scene
            .timeline
            .curve_editor(curve, f64::from(dope.height))
            .data_to_screen([2.2, 0.92]);
        for y in [y as u32, dope.y as u32 + 26 + 14] {
            let [r, g, b, a] = mark(x as u32, y);
            assert!(
                r > 220 && g > 180 && b < 165 && a == 255,
                "selected key at {x}, {y}"
            );
        }
        if let Some(directory) = &artifact_dir {
            match_golden(&directory.join(file), &image, GoldenTolerance::default()).unwrap();
        }
    }
}
