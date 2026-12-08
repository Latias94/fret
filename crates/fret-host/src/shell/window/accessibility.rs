use std::sync::Arc;

use accesskit::Rect;
use accesskit_xplat::{Adapter, EventHandler, WindowEvent as AccessEvent};
#[cfg(not(target_os = "android"))]
use winit::raw_window_handle::HasWindowHandle;
use winit::{
    event::WindowEvent,
    event_loop::ActiveEventLoop,
    window::{Window, WindowId},
};

use super::{NativeWindow, surface_origin};
use crate::session::{HostError, HostEvent, HostEventProxy};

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
