use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use accesskit::Rect;
use accesskit_xplat::{Adapter, EventHandler, WindowEvent as AccessEvent};
use fret_core::{
    GestureId, GestureSpec, InputDeviceId, PointerButton, PointerId, ScrollWriteLease,
    SequencePhase, UiTree, WakeReason,
    input::{ScrollPhase, ScrollSessionState, ScrollSourceId},
    semantics::{Orientation, SemanticsRole},
};
#[cfg(not(target_os = "android"))]
use winit::raw_window_handle::HasWindowHandle;
use winit::{
    event::WindowEvent,
    event_loop::ActiveEventLoop,
    window::{Window, WindowId},
};

use super::{NativeWindow, surface_origin};
use crate::a11y::A11yScrollFrame;
use crate::driver_core::{MOMENTUM_HANDOFF_WINDOW, NativeScroll};
use crate::session::{HostError, HostEvent, HostEventProxy, HostedSurface};

#[derive(Debug, Default)]
pub(in crate::session) struct AccessibilityScroll {
    wheel_until: Option<Instant>,
    phased: HashMap<ScrollSourceId, Instant>,
    pointers: HashMap<GestureId, ScrollWriter>,
}

#[derive(Debug, Clone, Copy)]
enum ScrollWriter {
    Pan,
    ScrollBar(ScrollWriteLease),
}

impl AccessibilityScroll {
    pub(in crate::session) fn observe(&mut self, scroll: NativeScroll, now: Instant) {
        let until = now + MOMENTUM_HANDOFF_WINDOW;
        let source = scroll.sample.source;
        match (scroll.state, scroll.sample.phase) {
            (None, _) => self.wheel_until = Some(until),
            (Some(ScrollSessionState::RetiredTail), _) | (Some(_), ScrollPhase::Cancelled) => {
                self.phased.remove(&source);
            }
            (Some(ScrollSessionState::AwaitMomentum), ScrollPhase::Ended) => {
                if let Some(deadline) = self.phased.get_mut(&source) {
                    *deadline = until;
                }
            }
            (Some(ScrollSessionState::AwaitMomentum), _) => {}
            (Some(_), ScrollPhase::Ended) => {
                self.phased.remove(&source);
            }
            (Some(_), _) => {
                self.phased.insert(source, until);
            }
        }
    }

    fn is_active(&mut self, tree: &UiTree, now: Instant) -> bool {
        self.phased.retain(|_, until| now < *until);
        self.pointers.retain(|&gesture, writer| {
            tree.gesture_arena().sequence(gesture).is_some_and(|seq| {
                seq.phase == SequencePhase::Won
                    && match writer {
                        ScrollWriter::Pan => {
                            tree.scroll_session_state(seq.surface, seq.key.scroll_source())
                                == Some(ScrollSessionState::Direct)
                        }
                        ScrollWriter::ScrollBar(lease) => {
                            tree.scroll_write_lease(lease.node, lease.axis) == Some(*lease)
                        }
                    }
            })
        });
        !self.phased.is_empty()
            || !self.pointers.is_empty()
            || self.wheel_until.is_some_and(|until| now < until)
    }
}

impl HostedSurface {
    pub(in crate::session) fn observe_accessibility_pointer(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
    ) {
        let tree = &self.tree;
        let Some(gesture) =
            tree.pointer_gesture_for_device(self.root, device, pointer, PointerButton::Primary)
        else {
            return;
        };
        if self.accessibility_scroll.pointers.contains_key(&gesture) {
            return;
        }
        let Some(winner) = tree.gesture_arena().winner_registration(gesture) else {
            return;
        };
        let writer = match winner.spec {
            GestureSpec::ScrollPan { .. } => ScrollWriter::Pan,
            GestureSpec::FreeDrag { .. } => {
                let Some(bar) = tree
                    .semantic_node(winner.owner.node)
                    .filter(|node| node.role == SemanticsRole::ScrollBar)
                else {
                    return;
                };
                let axis = match bar.orientation {
                    Some(Orientation::Horizontal) => 0,
                    Some(Orientation::Vertical) => 1,
                    None => return,
                };
                let Some(lease) = bar
                    .controls
                    .iter()
                    .find_map(|&viewport| tree.scroll_write_lease(viewport, axis))
                else {
                    return;
                };
                ScrollWriter::ScrollBar(lease)
            }
            _ => return,
        };
        self.accessibility_scroll.pointers.insert(gesture, writer);
    }
}

pub(in crate::session) fn sample_accessibility_scroll(
    ui: &mut HostedSurface,
    sampled_at: &mut Option<Instant>,
    now: Instant,
) -> A11yScrollFrame {
    let dt = sampled_at.replace(now).map_or(Duration::ZERO, |previous| {
        now.saturating_duration_since(previous)
    });
    let scrolling = ui.accessibility_scroll.is_active(&ui.tree, now)
        || ui.tree.has_active_animations()
            && ui
                .tree
                .surface_wake_snapshot(ui.root, ui.tree.frame_monotonic_ns())
                .is_some_and(|wake| {
                    wake.sources.iter().any(|source| {
                        matches!(
                            source.reason,
                            WakeReason::Scroll | WakeReason::TextSelectionScroll
                        )
                    })
                });
    A11yScrollFrame { dt, scrolling }
}

struct WindowAccessHandler {
    window_id: WindowId,
    proxy: HostEventProxy,
}

impl EventHandler for WindowAccessHandler {
    fn handle_accesskit_event(&self, event: AccessEvent) {
        let _ = self.proxy.send_event(HostEvent::Accessibility {
            window_id: self.window_id,
            event,
        });
    }
}

pub(super) fn attach(
    _event_loop: &dyn ActiveEventLoop,
    window: &dyn Window,
    proxy: HostEventProxy,
) -> Result<Adapter, HostError> {
    let handler = Arc::new(WindowAccessHandler {
        window_id: window.id(),
        proxy,
    });
    #[cfg(not(target_os = "android"))]
    let mut adapter = Adapter::with_combined_handler(window.window_handle()?.as_raw(), handler);
    #[cfg(target_os = "android")]
    let mut adapter = {
        use winit::platform::android::ActiveEventLoopExtAndroid;
        Adapter::with_combined_handler(_event_loop.android_app(), handler)
    };
    adapter.set_focus(window.has_focus());
    sync_bounds(&mut adapter, window);
    Ok(adapter)
}

fn sync_bounds(adapter: &mut Adapter, window: &dyn Window) {
    let outer = window.outer_position().unwrap_or_default().cast::<f64>();
    let inner = surface_origin(window).unwrap_or_default().cast::<f64>();
    let outer_size = window.outer_size().cast::<f64>();
    let inner_size = window.surface_size().cast::<f64>();
    adapter.set_window_bounds(
        Rect::from_origin_size((outer.x, outer.y), (outer_size.width, outer_size.height)),
        Rect::from_origin_size((inner.x, inner.y), (inner_size.width, inner_size.height)),
    );
}

impl NativeWindow {
    pub(in crate::session) fn sync_accessibility_geometry(&mut self, event: &WindowEvent) {
        match *event {
            WindowEvent::Focused(focused) => self.accesskit.set_focus(focused),
            WindowEvent::Moved(_)
            | WindowEvent::SurfaceResized(_)
            | WindowEvent::ScaleFactorChanged { .. } => {
                sync_bounds(&mut self.accesskit, self.window.as_ref());
            }
            _ => {}
        }
    }
}

#[test]
fn scroll_handoff_stays_active_until_momentum_ends_or_the_handoff_expires() {
    let tree = UiTree::new();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut scrolling = AccessibilityScroll::default();
    let source = ScrollSourceId {
        device: InputDeviceId(1),
        pointer: PointerId::Mouse,
        sequence: fret_core::PhysicalSequenceId(1),
    };
    let sample = |phase, state| {
        let mut scroll = NativeScroll::cancel(source, 0);
        scroll.sample.phase = phase;
        scroll.state = Some(state);
        scroll
    };
    let begin = sample(ScrollPhase::Started, ScrollSessionState::Direct);
    let handoff = sample(ScrollPhase::Ended, ScrollSessionState::AwaitMomentum);
    scrolling.observe(begin, at(0));
    scrolling.observe(handoff, at(10));
    scrolling.observe(
        sample(ScrollPhase::Moved, ScrollSessionState::AwaitMomentum),
        at(80),
    );
    assert!(scrolling.is_active(&tree, at(129)));
    assert!(!scrolling.is_active(&tree, at(130)));

    scrolling.observe(begin, at(200));
    scrolling.observe(handoff, at(210));
    scrolling.observe(
        sample(ScrollPhase::Moved, ScrollSessionState::NativeMomentum),
        at(220),
    );
    assert!(scrolling.is_active(&tree, at(331)));
    scrolling.observe(
        sample(ScrollPhase::Ended, ScrollSessionState::NativeMomentum),
        at(332),
    );
    assert!(!scrolling.is_active(&tree, at(332)));
}

#[test]
fn scrollbar_gesture_is_scroll_motion_while_it_holds_the_viewport_lease() {
    use fret_core::{InputEvent, input::PointerPhase, text::TextLayoutCache};
    use fret_render::UiSurface;

    use crate::session::input::surface_input;

    let mut tree = UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut controls = fret_base::BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            fret_data::parse_blueprint(
                r#"
                @fret(1)
                template Main {
                    scroll_bar {
                        width: 120px
                        height: 80px
                        orientation: "vertical"
                        visibility: "always"
                        scroll_view @part(viewport) {
                            key: "viewport"
                            width: 100px
                            height: 80px
                            scroll-axis: "vertical"
                            box { width: 100px; height: 300px; flex-shrink: 0 }
                        }
                        box @part(track) {
                            width: 12px
                            height: 80px
                            box @part(thumb) { key: "thumb"; width: 12px; height: 12px }
                        }
                    }
                }
                "#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let viewport = tree.find_by_key(root, "viewport").unwrap();
    let thumb = tree.find_by_key(root, "thumb").unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    ui.layout(
        UiSurface::ScreenOverlay {
            width: 120.0,
            height: 80.0,
            scale_factor: 1.0,
        },
        &mut TextLayoutCache::new(),
    );
    assert_eq!(ui.tree.scroll_limit(viewport), [0.0, 220.0]);
    let rect = ui.tree.bounds(thumb).unwrap();
    let point = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
    let pointer = PointerId::Mouse;
    let _ = surface_input(
        &mut ui,
        &PointerPhase::Down(PointerButton::Primary).at(pointer, point),
        |_| None,
    );
    ui.observe_accessibility_pointer(InputDeviceId::DEFAULT, pointer);
    let mut sampled_at = None;
    let now = Instant::now();
    assert!(ui.tree.scroll_write_lease(viewport, 1).is_some());
    assert!(sample_accessibility_scroll(&mut ui, &mut sampled_at, now).scrolling);

    let _ = surface_input(&mut ui, &InputEvent::PointerCancel { id: pointer }, |_| {
        None
    });
    assert!(ui.tree.scroll_write_lease(viewport, 1).is_none());
    assert!(!sample_accessibility_scroll(&mut ui, &mut sampled_at, now).scrolling);
}

#[test]
fn accesskit_callbacks_wake_the_host_and_keep_their_window_and_order() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use accesskit::{Action, ActionRequest, NodeId, TreeId};
    use winit::event_loop::{EventLoopProxy, EventLoopProxyProvider};

    #[derive(Debug, Default)]
    struct Wakeups(AtomicUsize);
    impl EventLoopProxyProvider for Wakeups {
        fn wake_up(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let wakeups = Arc::new(Wakeups::default());
    let (proxy, receiver) = HostEventProxy::channel(EventLoopProxy::new(wakeups.clone()));
    let window_id = WindowId::from_raw(42);
    let handler = WindowAccessHandler { window_id, proxy };
    for event in [
        AccessEvent::InitialTreeRequested,
        AccessEvent::ActionRequested(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: NodeId(7),
            data: None,
        }),
        AccessEvent::AccessibilityDeactivated,
    ] {
        handler.handle_accesskit_event(event);
    }
    let events: Vec<_> = receiver
        .try_iter()
        .map(|event| match event {
            HostEvent::Accessibility {
                window_id: id,
                event,
            } if id == window_id => event,
            _ => panic!("expected an accessibility event for the originating window"),
        })
        .collect();
    assert_eq!(wakeups.0.load(Ordering::Relaxed), 3);
    assert!(matches!(
        events.as_slice(),
        [
            AccessEvent::InitialTreeRequested,
            AccessEvent::ActionRequested(ActionRequest {
                action: Action::Click,
                target_node: NodeId(7),
                ..
            }),
            AccessEvent::AccessibilityDeactivated,
        ]
    ));
}
