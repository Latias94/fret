#![cfg(not(target_arch = "wasm32"))]

use fret_host::{ContinuousGrab, ContinuousGrabMode, CursorGrab};

#[test]
fn locked_grab_uses_device_motion_exclusively_and_restores_origin() {
    let mut grab = ContinuousGrab::new();
    let mut grabs = Vec::new();
    let mut warps = Vec::new();
    let origin = [140.0, 220.0];

    let mode = grab.begin(
        Some(origin),
        [800.0, 600.0],
        |m| {
            grabs.push(m);
            m == CursorGrab::Lock || m == CursorGrab::Release
        },
        |p| {
            warps.push(p);
            true
        },
    );
    assert_eq!(mode, ContinuousGrabMode::Locked);
    assert!(grab.uses_device_motion());
    assert!(!grab.is_warp());
    assert!(warps.is_empty());

    // Raw device motion passes through; window cursor moves are ignored to avoid double deltas.
    assert_eq!(grab.on_device_motion([18.5, -4.0]), Some([18.5, -4.0]));
    assert_eq!(
        grab.on_cursor_moved([200.0, 220.0], |p| {
            warps.push(p);
            true
        }),
        None
    );

    // Release / Escape / Blur restores the exact press origin.
    let restored = grab.end(
        |m| {
            grabs.push(m);
            true
        },
        |p| {
            warps.push(p);
            true
        },
    );
    assert_eq!(restored, Some(origin));
    assert_eq!(warps, vec![origin]);
    assert_eq!(grabs, vec![CursorGrab::Lock, CursorGrab::Release]);
    assert!(!grab.is_active());
}

#[test]
fn failed_lock_degrades_to_warp_suppresses_echoes_and_scrubs_infinitely() {
    let mut grab = ContinuousGrab::new();
    let mut grabs = Vec::new();
    let mut warps = Vec::new();
    let origin = [640.0, 310.0];
    let bounds = [800.0, 600.0];

    let mode = grab.begin(
        Some(origin),
        bounds,
        |m| {
            grabs.push(m);
            m != CursorGrab::Lock
        },
        |p| {
            warps.push(p);
            true
        },
    );
    assert_eq!(
        mode,
        ContinuousGrabMode::Warp {
            anchor: [400.0, 300.0],
            pending_warp: Some([400.0, 300.0]),
        }
    );
    assert!(!grab.uses_device_motion());
    assert!(grab.is_warp());
    assert_eq!(warps, vec![[400.0, 300.0]]);

    // Raw DeviceEvent::PointerMotion must be suppressed in Warp mode (single displacement source).
    assert_eq!(grab.on_device_motion([50.0, 0.0]), None);

    // Initial synthetic warp echo at the center anchor must produce zero displacement.
    assert_eq!(
        grab.on_cursor_moved([400.0, 300.0], |p| {
            warps.push(p);
            true
        }),
        None
    );

    // Simulate > 10,000 px of continuous rightward scrubbing across an 800 px window.
    let mut total_dx = 0.0;
    let mut cursor_x = 400.0;
    for _ in 0..60 {
        cursor_x += 220.0;
        if cursor_x >= 780.0 {
            cursor_x = 780.0;
        }
        let prev_warps = warps.len();
        let delta = grab.on_cursor_moved([cursor_x, 300.0], |p| {
            warps.push(p);
            true
        });
        let [dx, dy] = delta.expect("non-echo move emits displacement");
        assert_eq!(dy, 0.0);
        total_dx += dx;
        if warps.len() > prev_warps {
            let anchor = *warps.last().unwrap();
            // An in-flight pre-warp move near the edge must emit its tiny real delta without
            // spiking or cancelling the pending warp echo.
            let pre_warp = grab.on_cursor_moved([782.0, 300.0], |p| {
                warps.push(p);
                true
            });
            assert_eq!(pre_warp, Some([2.0, 0.0]));
            total_dx += 2.0;
            // Synthetic echo from edge warp must still be suppressed completely.
            assert_eq!(
                grab.on_cursor_moved(anchor, |p| {
                    warps.push(p);
                    true
                }),
                None
            );
            cursor_x = anchor[0];
        }
    }
    assert_eq!(
        total_dx, 11_460.0,
        "expected exact 30*(220+160+2)=11460px infinite warp scrub, got {total_dx}"
    );
    assert_eq!(warps.len(), 31, "expected 1 initial + 30 edge warps");

    // Ending on release/Escape/blur restores the exact original press position.
    let restored = grab.end(
        |m| {
            grabs.push(m);
            true
        },
        |p| {
            warps.push(p);
            true
        },
    );
    assert_eq!(restored, Some(origin));
    assert_eq!(warps.last().copied(), Some(origin));
    assert!(!grab.is_active());
}

#[test]
fn confined_grab_uses_each_finite_window_displacement_once() {
    let mut grab = ContinuousGrab::new();
    assert_eq!(
        grab.begin(
            Some([100.0, 80.0]),
            [800.0, 600.0],
            |mode| mode == CursorGrab::Confine,
            |_| false
        ),
        ContinuousGrabMode::Confined,
    );
    assert!(!grab.uses_device_motion());
    for (position, expected) in [
        ([112.0, 76.0], Some([12.0, -4.0])),
        ([112.0, 76.0], None),
        ([f64::NAN, 0.0], None),
        ([108.0, 78.0], Some([-4.0, 2.0])),
    ] {
        assert_eq!(grab.on_device_motion([12.0, -4.0]), None);
        assert_eq!(
            grab.on_cursor_moved(position, |_| panic!("a confined pointer cannot warp")),
            expected
        );
    }
    assert_eq!(
        grab.end(|mode| mode == CursorGrab::Release, |_| true),
        Some([100.0, 80.0])
    );
    assert_eq!(grab.on_cursor_moved([108.0, 78.0], |_| false), None);
}
