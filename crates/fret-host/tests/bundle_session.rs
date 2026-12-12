#![cfg(not(target_arch = "wasm32"))]

use std::time::{Duration, Instant};

use fret_base::{BaseRuntime, CONTROL_TAGS};
use fret_core::{
    ClockDomain, FrameClockSample, InputEvent, InputResponse, KeyCode, KeyStroke, PointerButton,
    PointerId, UiAction, UiTree, UiValue, WakeDemand, layout::ViewportMetrics,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, PathPrivacy,
    frame::{PublishedAction, SurfaceFrameInput},
    runtime::{BundleMountOptions, MountedBundle},
};
use fret_host::{
    ClipboardService, HostApp, HostCommand, HostSessionDriver, HostWindowId, SurfaceId,
    session::HostedSurface,
};

#[path = "support/bundle_fixture.rs"]
mod bundle_fixture;

const SOURCE: &str = r#"@fret(1)
extern readonly fade: Ratio = "bundle.fade"

action changed(Bool) = "bundle.changed"

keyframes appear { from { opacity: 0 } to { opacity: 1.0 } }

export component App() {
    state enabled: Bool = false
    state direct: Bool = false

    col(w: .fill, h: .fill) {
        toggle &toggle(value: enabled) {
            on change(next) => {
                set enabled = next
                emit changed(next)
            }
            frame &trigger(w: $view.w / 2, h: 40px, bg: #567, opacity: fade) as part trigger
        }
        if enabled {
            base_button &extra(key: "extra") {
                frame(w: 40px, h: 30px) as part trigger
            }
            frame &meter(w: 40px, h: 20px, bg: #48d)
                @animation(
                    track: "appear",
                    frames: appear,
                    delay: 250ms,
                    duration: 200ms,
                    curve: .linear,
                    fill: .both,
                )
        }
        toggle &direct_toggle(value <=> direct) {
            frame(w: 40px, h: 16px) as part trigger
        }
    }
}
"#;

struct App {
    mount: MountedBundle,
    actions: Vec<PublishedAction>,
    errors: Vec<String>,
}

impl HostApp for App {
    fn frame_bundles(&mut self, id: SurfaceId) -> impl Iterator<Item = &mut MountedBundle> {
        (id == SurfaceId::ROOT)
            .then_some(&mut self.mount)
            .into_iter()
    }

    fn on_actions(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        _event: Option<&InputEvent>,
        _response: &mut InputResponse,
        _clipboard: &mut ClipboardService,
        _text: &mut TextLayoutCache,
    ) -> Vec<HostCommand> {
        assert_eq!(id, SurfaceId::ROOT);
        self.actions.extend(ui.take_published_actions());
        Vec::new()
    }

    fn on_error(&mut self, _window: HostWindowId, error: &str) {
        self.errors.push(error.into());
    }
}

fn dispatch(
    ui: &mut HostedSurface,
    app: &mut App,
    input: SurfaceFrameInput,
    text: &mut TextLayoutCache,
    event: InputEvent,
) {
    ui.prepare_input_layout(SurfaceId::ROOT, &event, input, text, app)
        .unwrap();
    let mut response = ui.controls.dispatch(
        &mut ui.tree,
        &mut ui.store,
        ui.root,
        event.clone(),
        Default::default(),
    );
    assert!(response.consumed, "{event:?}");
    let commands = ui.settle_input_with_app(
        app,
        &mut ClipboardService::default(),
        (HostWindowId::PRIMARY, SurfaceId::ROOT),
        Some(&event),
        &mut response,
        text,
    );
    assert!(commands.is_empty());
    assert!(app.errors.is_empty(), "{:?}", app.errors);
}

#[test]
fn binary_mount_shares_host_input_publication_inspection_and_wake_scheduling() {
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let fade = store.path("bundle.fade");
    assert!(store.set(fade, 0.75.into()));
    let mount = bundle_fixture::compile_bundle(SOURCE)
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                package: Some("bundle_session"),
                extern_paths: &[fade],
                actions: &["bundle.changed"],
                tags: CONTROL_TAGS,
                capture_properties: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut controls = BaseRuntime::default();
    controls
        .attach_bundle(&mut tree, &mut store, &mount)
        .unwrap();
    let toggle_node = mount.named_node("toggle").unwrap();
    let trigger = mount.named_node("trigger").unwrap();
    let toggle = controls.control(toggle_node).unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, mount.root());
    let mut app = App {
        mount,
        actions: Vec::new(),
        errors: Vec::new(),
    };
    let mut text = TextLayoutCache::new();
    let input = SurfaceFrameInput::new(ui.root, ViewportMetrics::new([240.0, 120.0]), 1.0, 0.016);
    let start = Instant::now();
    let frame = ui
        .step_with_app_at(SurfaceId::ROOT, input, start, &mut text, &mut app)
        .unwrap();
    assert!(frame.repainted);
    assert_eq!(frame.wake, WakeDemand::Parked);
    assert_eq!(
        ui.controls.state(toggle).unwrap().accepted_value(),
        &false.into()
    );
    let bounds = ui.tree.bounds(trigger).unwrap();
    assert_eq!(bounds.width, 120.0);

    {
        let mut trace = ui
            .inspect_bundle_style(&mut app.mount, Some(trigger))
            .unwrap();
        let opacity = trace.find(|property| property.name == "opacity").unwrap();
        assert_eq!(opacity.value, Some(&0.75.into()));
        assert_eq!(opacity.origin, "inline");
        assert_eq!(opacity.dependencies, vec![fade]);
    }
    assert!(ui.store.set_privacy(fade, PathPrivacy::Secret));
    assert_eq!(
        ui.inspect_bundle_style(&mut app.mount, Some(trigger))
            .unwrap()
            .find(|property| property.name == "opacity")
            .unwrap()
            .value,
        None
    );
    assert!(ui.store.set_privacy(fade, PathPrivacy::Public));
    assert_eq!(
        ui.inspect_bundle_style(&mut app.mount, None)
            .unwrap()
            .count(),
        0
    );

    let input = SurfaceFrameInput::new(ui.root, ViewportMetrics::new([280.0, 120.0]), 1.0, 0.016);
    ui.prepare_input_layout(
        SurfaceId::ROOT,
        &InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [0.0, 0.0],
            delta: [0.0, 0.0],
        },
        input,
        &mut text,
        &mut app,
    )
    .unwrap();
    let resized = ui.tree.bounds(trigger).unwrap();
    assert_eq!(resized.width, 140.0);
    let old_right = bounds.x + bounds.width;
    let new_right = resized.x + resized.width;
    let point = [
        (old_right + new_right) * 0.5,
        resized.y + resized.height * 0.5,
    ];
    assert!(point[0] > old_right && point[0] < new_right);
    assert!(resized.contains(point[0], point[1]));
    for event in [
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary,
        },
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary,
        },
    ] {
        dispatch(&mut ui, &mut app, input, &mut text, event);
    }
    assert_eq!(ui.tree.bounds(trigger).unwrap().width, 140.0);
    let state = ui.controls.state(toggle).unwrap();
    assert_eq!(state.accepted_value(), &true.into());
    assert_eq!(state.draft_phase(), None);
    let extra = ui.tree.find_by_key(ui.root, "extra").unwrap();
    let extra_control = ui.controls.control(extra).unwrap();
    let meter = app.mount.named_node("meter").unwrap();
    assert_eq!(ui.tree.style(meter).unwrap().opacity, 0.0);

    let started = start + Duration::from_millis(16);
    assert!(ui.tree.admit_anim_frame_requests(ui.root));
    let frame = ui
        .step_with_app_at(SurfaceId::ROOT, input, started, &mut text, &mut app)
        .unwrap();
    let deadline = ui.next_deadline(started).unwrap();
    assert!(deadline > started);
    assert!(deadline <= started + Duration::from_millis(250));
    let now_ns = ui.tree.frame_monotonic_ns();
    let due_ns = now_ns + deadline.duration_since(started).as_nanos() as u64;
    let wake = WakeDemand::OneShotDeadline {
        deadline_ns: due_ns,
    };
    assert_eq!(frame.wake, wake);
    assert!(!HostSessionDriver::should_present(wake, due_ns - 1));
    assert!(HostSessionDriver::should_present(wake, due_ns));

    let sim = ui.tree.motion_time_in(ClockDomain::Sim);
    let resumed = deadline + Duration::from_millis(100);
    let wall_clock = input.with_wall_clock(FrameClockSample {
        frame_epoch: ui.controls.frame_counter() + 1,
        dt_seconds: input.delta_seconds,
        monotonic_ns: due_ns + 100_000_000,
    });
    let frame = ui
        .step_with_app_at(SurfaceId::ROOT, wall_clock, resumed, &mut text, &mut app)
        .unwrap();
    assert_eq!(frame.wake, WakeDemand::ContinuousFrame);
    assert!((ui.tree.style(meter).unwrap().opacity - 0.5).abs() < 0.001);
    assert!(
        (ui.tree
            .motion_time_in(ClockDomain::Sim)
            .saturating_sub(sim)
            .as_secs_f32()
            - 0.016)
            .abs()
            < 0.000_001
    );

    assert!(ui.tree.set_focus_in(ui.root, trigger));
    let stroke = KeyStroke::logical(KeyCode::Space, Default::default());
    for event in [
        InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        },
        InputEvent::KeyUp { stroke },
    ] {
        dispatch(&mut ui, &mut app, input, &mut text, event);
    }
    assert_eq!(
        ui.controls.state(toggle).unwrap().accepted_value(),
        &false.into()
    );
    assert!(ui.controls.state(extra_control).is_none());
    assert!(ui.tree.admit_anim_frame_requests(ui.root));
    let frame = ui
        .step_with_app_at(
            SurfaceId::ROOT,
            input,
            resumed + Duration::from_millis(16),
            &mut text,
            &mut app,
        )
        .unwrap();
    assert!(frame.repainted);
    assert_eq!(frame.wake, WakeDemand::Parked);
    assert_eq!(ui.next_deadline(resumed), None);

    let direct_node = app.mount.named_node("direct_toggle").unwrap();
    let direct_toggle = ui.controls.control(direct_node).unwrap();
    let state = ui.controls.state(direct_toggle).unwrap();
    assert_eq!(state.accepted_value(), &false.into());
    let direct_trigger = state.part(fret_base::PartId("trigger")).unwrap();
    assert!(ui.tree.set_focus_in(ui.root, direct_trigger));
    let stroke = KeyStroke::logical(KeyCode::Space, Default::default());
    for event in [
        InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        },
        InputEvent::KeyUp { stroke },
    ] {
        dispatch(&mut ui, &mut app, input, &mut text, event);
    }
    let state = ui.controls.state(direct_toggle).unwrap();
    assert_eq!(state.accepted_value(), &true.into());
    assert_eq!(state.draft_phase(), None);

    assert_eq!(app.actions.len(), 2);
    for (published, expected) in app.actions.iter().zip([true, false]) {
        assert!(published.is_deliverable_in(&ui.tree));
        let UiAction::Trigger {
            action,
            payload,
            seat,
            surface,
            ..
        } = &published.action
        else {
            panic!("unexpected action: {published:?}");
        };
        assert_eq!(
            ui.store.action_interner().resolve(*action),
            Some("bundle.changed")
        );
        assert_eq!(payload, &Some(UiValue::Bool(expected)));
        assert_eq!(*seat, fret_core::SeatId::PRIMARY);
        assert_eq!(*surface, ui.surface_origin());
    }
}
