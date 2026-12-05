#![cfg(feature = "golden")]

use std::{path::Path, time::Duration};

use fret_data::parse_blueprint;
use fret_test::{
    Budget, FretTester,
    golden::{GoldenError, GoldenRenderer, GoldenTolerance},
};

#[test]
fn reads_srgb_pixels_and_keeps_gpu_counters() {
    let source = r#"@fret(1)

template Tile {
    box {
        width: 48px
        height: 32px
        bg: #235180
        box {
            width: 12px
            height: 12px
            bg: #ffba49
        }
    }
}
"#;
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
    capture
        .assert_golden(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens/tile.png"),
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
    scaled
        .assert_probes(
            "tile-1.5x",
            &[
                ([15, 12], [0xff, 0xba, 0x49, 255]),
                ([54, 30], [0x23, 0x51, 0x80, 255]),
            ],
            GoldenTolerance::default(),
        )
        .unwrap();
}

#[test]
fn screen_capture_blurs_the_backdrop_of_an_authored_popover() {
    let source = r#"@fret(1)

template Glass {
    box {
        width: 64px
        height: 48px
        bg: #000000
        box {
            width: 32px
            height: 48px
            bg: #ffffff
        }
        box {
            layer: "popover"
            position: "absolute"
            inset-left: 16px
            inset-top: 12px
            width: 32px
            height: 24px
            backdrop-blur: 6
        }
    }
}
"#;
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
    // The first dark-side pixel receives about 43% linear white, encoded to sRGB.
    let seam = [([32, 24], [176, 176, 176, 255])];
    let blur_tolerance = GoldenTolerance {
        max_channel_delta: 5,
        max_differing_pixels: 0,
    };
    offscreen
        .assert_probes("popover-backdrop-offscreen", &seam, blur_tolerance)
        .unwrap();
    tester.set_screen_overlay(true);
    tester.pump(Duration::ZERO).unwrap();
    let screen = renderer.capture(&tester, [64, 48]).unwrap();
    screen
        .assert_probes("popover-backdrop-screen", &seam, blur_tolerance)
        .unwrap();
    screen
        .assert_probes(
            "sharp-edges-outside-backdrop",
            &[([31, 8], [255; 4]), ([32, 8], [0, 0, 0, 255])],
            GoldenTolerance::default(),
        )
        .unwrap();
}
