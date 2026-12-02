#![cfg(feature = "golden")]

use std::{path::Path, time::Duration};

use fret_data::parse_blueprint;
use fret_test::{
    Budget, FretTester,
    golden::{GoldenError, GoldenRenderer, GoldenTolerance, match_golden},
};

#[test]
fn reads_srgb_pixels_and_keeps_gpu_counters() {
    let source = r##"
        template "Tile" {
            box width=48 height=32 bg="#235180" {
                box width=12 height=12 bg="#ffba49"
            }
        }
    "##;
    let mut tester =
        FretTester::mount(parse_blueprint(source).unwrap(), "Tile", (48.0, 32.0), &[]).unwrap();
    let mut renderer = GoldenRenderer::new().unwrap();
    assert!(matches!(
        renderer.capture(&tester, [48, 32]),
        Err(GoldenError::StalePaint)
    ));
    let frame = tester.pump(Duration::ZERO).unwrap();
    assert!(matches!(
        renderer.capture(&tester, [0, 32]),
        Err(GoldenError::Size([0, 32]))
    ));
    let capture = renderer.capture(&tester, [48, 32]).unwrap();
    assert_eq!(capture.image.pixel(36, 20), Some([0x23, 0x51, 0x80, 255]));
    assert_eq!(capture.image.pixel(3, 3), Some([0xff, 0xba, 0x49, 255]));
    Budget {
        draw_calls: Some(1),
        ..Budget::default()
    }
    .check(
        frame,
        0,
        capture.stats.draw_calls,
        capture.stats.instance_upload_bytes,
    )
    .unwrap();
    match_golden(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens/tile.png"),
        &capture.image,
        GoldenTolerance {
            max_channel_delta: 1,
            max_differing_pixels: 0,
        },
    )
    .unwrap();

    tester
        .tree
        .mark_dirty(tester.root(), fret_core::DirtyFlags::PAINT);
    assert!(matches!(
        renderer.capture(&tester, [48, 32]),
        Err(GoldenError::StalePaint)
    ));
    assert!(tester.pump(Duration::ZERO).unwrap().repainted);
    tester.set_scale_factor(1.5).unwrap();
    assert!(matches!(
        renderer.capture(&tester, [72, 48]),
        Err(GoldenError::StalePaint)
    ));
    tester.pump(Duration::ZERO).unwrap();
    assert!(matches!(
        renderer.capture(&tester, [48, 32]),
        Err(GoldenError::SizeMismatch {
            expected: [72, 48],
            actual: [48, 32]
        })
    ));
    let scaled = renderer.capture(&tester, [72, 48]).unwrap();
    assert_eq!(scaled.image.pixel(15, 12), Some([0xff, 0xba, 0x49, 255]));
    assert_eq!(scaled.image.pixel(54, 30), Some([0x23, 0x51, 0x80, 255]));
}

#[test]
fn screen_capture_blurs_the_backdrop_of_an_authored_popover() {
    let source = r##"
        template "Glass" {
            box width=64 height=48 bg="#000000" {
                box width=32 height=48 bg="#ffffff"
                box layer=popover position=absolute inset-left=16 inset-top=12 width=32 height=24 backdrop-blur=6
            }
        }
    "##;
    let mut tester =
        FretTester::mount(parse_blueprint(source).unwrap(), "Glass", (64.0, 48.0), &[]).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert!(
        tester
            .draw_list()
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, fret_render::DrawCmd::BackdropBlur { radius: 6.0, .. }))
    );
    let mut renderer = GoldenRenderer::new().unwrap();
    let offscreen = renderer.capture(&tester, [64, 48]).unwrap();
    // Since W1b, UiSurface::Offscreen blurs earlier paint just like ScreenOverlay.
    let [r, g, b, a] = offscreen.image.pixel(32, 24).unwrap();
    assert!(
        (171..=181).contains(&r) && [g, b, a] == [r, r, 255],
        "{r},{g},{b},{a}"
    );
    tester.set_screen_overlay(true);
    tester.pump(Duration::ZERO).unwrap();
    let screen = renderer.capture(&tester, [64, 48]).unwrap();
    assert_eq!(screen.image.pixel(31, 8), Some([255; 4]));
    assert_eq!(screen.image.pixel(32, 8), Some([0, 0, 0, 255]));
    // The first dark-side pixel receives about 43% linear white, encoded to sRGB.
    let [r, g, b, a] = screen.image.pixel(32, 24).unwrap();
    assert!(
        (171..=181).contains(&r) && [g, b, a] == [r, r, 255],
        "{r},{g},{b},{a}"
    );
}
