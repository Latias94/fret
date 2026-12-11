use fret_base::WriteOutcome;
use fret_core::{
    EditPhase, FrameClockSample, InputEvent, KeyCode, KeyStroke, PointerButton, PointerId, SeatId,
    WakeDemand,
    input::PointerPhase,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsRole},
};

use super::Scene;

const SOURCE: &str = r#"@fret(1)
extern current: Int
action page_request(Int)
component AutoplayCarousel(page: Int) wraps headless::Carousel {
    event change(Int)
    col(key: "carousel", w: 150px, wrap: true, autoplay: 100, page: page) {
        button(key: "autoplay", w: 80px, h: 24px) as part autoplay_toggle
        row(w: 150px, h: 60px) as part slide
        row(w: 150px, h: 60px) as part slide
    }
}
export component Main() {
    col {
        AutoplayCarousel(page: current) {
            on change(value) => emit page_request(value)
        }
        button(key: "outside", value: "Outside", w: 300px, h: 30px)
    }
}
"#;

fn at(scene: &mut Scene, ms: u64) {
    scene.base.advance_with_timer_clock(
        &mut scene.tree,
        &mut scene.store,
        FrameClockSample {
            frame_epoch: ms + 1,
            dt_seconds: 0.0,
            monotonic_ns: ms * 1_000_000,
        },
    );
    scene.layout();
}

fn wake(scene: &Scene, ms: u64) -> WakeDemand {
    scene
        .base
        .surface_timer_wake_demand(&scene.tree, scene.mount.root(), ms * 1_000_000)
        .demand
}

fn hover(scene: &mut Scene, key: &str) {
    scene.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: scene.center(key),
        delta: [0.0, 0.0],
    });
}

fn toggle_semantics(scene: &Scene, paused: bool) {
    let toggle = scene.node("autoplay");
    let semantics = scene.tree.semantic_node(toggle).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Button);
    assert_eq!(semantics.label.as_deref(), Some("Pause autoplay"));
    assert_eq!(semantics.pressed, Some(paused));
    assert!(semantics.actions.contains(SemanticsActions::ACTIVATE));
    assert_eq!(
        scene.tree.state_attr(toggle, "data-autoplay"),
        Some(if paused { "paused" } else { "playing" }),
    );
}

#[test]
fn carousel_user_pause_survives_hover_focus_and_window_blur_until_resumed() {
    let mut scene = Scene::new(SOURCE, &[("current", 1_i64.into())]);
    let surface = scene.mount.root();
    let toggle = scene.node("autoplay");
    let outside = scene.node("outside");
    at(&mut scene, 0);
    assert_eq!(
        wake(&scene, 0),
        WakeDemand::OneShotDeadline {
            deadline_ns: 100_000_000
        }
    );
    toggle_semantics(&scene, false);

    assert!(scene.tree.set_focus_in(surface, toggle));
    assert!(
        scene
            .send(InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
                repeat: false,
            })
            .consumed
    );
    toggle_semantics(&scene, true);
    assert_eq!(wake(&scene, 0), WakeDemand::Parked);

    hover(&mut scene, "autoplay");
    scene.send(InputEvent::WindowFocus(false));
    at(&mut scene, 450);
    assert_eq!(wake(&scene, 450), WakeDemand::Parked);
    scene.send(InputEvent::WindowFocus(true));
    assert!(scene.tree.set_focus_in(surface, outside));
    hover(&mut scene, "outside");
    at(&mut scene, 900);
    toggle_semantics(&scene, true);
    assert_eq!(wake(&scene, 900), WakeDemand::Parked);
    assert!(scene.tree.pending_actions().is_empty());
    assert_eq!(scene.state("carousel").accepted_value().as_i64(), Some(1));

    let request = SemanticActionRequest::new(&scene.tree, toggle, SemanticsActions::ACTIVATE, None);
    let dispatched = scene.base.dispatch_semantic_detailed(
        &mut scene.tree,
        &mut scene.store,
        surface,
        SeatId::PRIMARY,
        request,
    );
    assert!(dispatched.handled && dispatched.consumed_activate);
    assert!(dispatched.edit_key.is_none());
    toggle_semantics(&scene, false);
    assert_eq!(
        wake(&scene, 900),
        WakeDemand::OneShotDeadline {
            deadline_ns: 1_000_000_000
        }
    );
    at(&mut scene, 999);
    assert!(scene.state("carousel").edit_key().is_none());
    assert!(scene.tree.pending_actions().is_empty());
    at(&mut scene, 1000);
    let edit = scene.state("carousel").edit_key().unwrap();
    let batch = scene
        .store
        .publish_frame(&mut scene.tree, [&mut scene.mount])
        .unwrap();
    let [request] = batch.actions.as_slice() else {
        panic!("expected one autoplay request: {batch:?}")
    };
    assert_eq!(request.edit_phase(), Some(EditPhase::Commit));
    assert_eq!(scene.base.edit_key_for_action(&request.action), Some(edit));
    assert_eq!(scene.state("carousel").accepted_value().as_i64(), Some(1));
    assert_eq!(wake(&scene, 1000), WakeDemand::Parked);

    // Pause by mouse while a page change is in flight. The page may settle while paused.
    let point = scene.center("autoplay");
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        assert!(scene.send(phase.at(PointerId::Mouse, point)).consumed);
    }
    toggle_semantics(&scene, true);
    assert!(scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        edit,
        WriteOutcome::Accepted {
            canonical: 2_i64.into(),
            revision: 2
        },
    ));
    assert!(scene.tree.set_focus_in(surface, outside));
    hover(&mut scene, "outside");
    at(&mut scene, 1500);
    assert_eq!(scene.state("carousel").accepted_value().as_i64(), Some(2));
    assert_eq!(wake(&scene, 1500), WakeDemand::Parked);
    assert!(scene.state("carousel").edit_key().is_none());
}

#[test]
fn carousel_pause_api_releases_the_deadline_and_resumes_from_the_sampled_time() {
    let mut scene = Scene::new(SOURCE, &[("current", 1_i64.into())]);
    let carousel = scene.base.control(scene.node("carousel")).unwrap();
    at(&mut scene, 0);
    scene.base.sample_timer_time(&scene.tree, 40_000_000);
    assert!(
        scene
            .base
            .set_carousel_autoplay_paused(&mut scene.tree, carousel, true)
    );
    assert_eq!(scene.base.carousel_autoplay_paused(carousel), Some(true));
    assert_eq!(wake(&scene, 40), WakeDemand::Parked);
    assert!(
        !scene
            .base
            .set_carousel_autoplay_paused(&mut scene.tree, carousel, true)
    );
    scene.base.sample_timer_time(&scene.tree, 60_000_000);
    assert!(
        scene
            .base
            .set_carousel_autoplay_paused(&mut scene.tree, carousel, false)
    );
    assert_eq!(scene.base.carousel_autoplay_paused(carousel), Some(false));
    assert_eq!(
        wake(&scene, 60),
        WakeDemand::OneShotDeadline {
            deadline_ns: 160_000_000
        }
    );
}

#[test]
fn carousel_clickable_card_taps_and_horizontal_drags_are_exclusive() {
    let source = SOURCE
        .replace("@fret(1)", "@fret(1)\naction activated()")
        .replace(
            "row(w: 150px, h: 60px) as part slide",
            r#"row(w: 150px, h: 60px) as part slide {
                button(key: "card", w: 150px, h: 60px) {
                    on click => emit activated()
                }
            }"#,
        );
    let mut scene = Scene::new(&source, &[("current", 1.into())]);
    scene.click("card");
    assert!(
        matches!(scene.actions().as_slice(), [fret_core::UiAction::Trigger { action, .. }] if scene.store.action_interner().resolve(*action) == Some("activated"))
    );
    let point = scene.center("card");
    let end = [point[0] - 60.0, point[1]];
    scene.send(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    scene.send(PointerPhase::Move([-60.0, 0.0]).at(PointerId::Mouse, end));
    scene.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
    assert!(
        matches!(scene.actions().as_slice(), [fret_core::UiAction::Trigger { action, payload: Some(value), .. }] if scene.store.action_interner().resolve(*action) == Some("page_request") && value.as_i64() == Some(2))
    );
}
