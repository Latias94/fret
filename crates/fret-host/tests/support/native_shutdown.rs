use std::collections::HashMap;

use crate::dock::{Dockspace, PresentationReceipt};

use super::*;

#[test]
fn session_exit_consults_the_main_window_and_floating_windows_before_retirement() {
    struct App(Vec<HostWindowId>);
    impl HostApp for App {
        fn on_close(&mut self, plan: &ClosePlan, reason: CloseReason) -> CloseDecision {
            assert_eq!(reason, CloseReason::SessionExit);
            self.0.push(plan.window());
            if plan.window() == HostWindowId(2) {
                CloseDecision::Defer
            } else {
                CloseDecision::Allow
            }
        }
    }

    let mut dock = Dockspace::default();
    let primary = HostWindowId::PRIMARY;
    assert!(dock.register(SurfaceId::ROOT, primary));
    for window in [HostWindowId(2), HostWindowId(3)] {
        let ticket = dock
            .begin_presentation(SurfaceId(window.0), window)
            .unwrap();
        assert!(
            dock.acknowledge(ticket, PresentationReceipt::Presented(window))
                .is_some()
        );
    }
    let mut app = App(Vec::new());
    let mut deferred = HashMap::new();
    let plans = exit_plans(&mut dock, &mut deferred, &mut app);
    assert_eq!(app.0, [primary, HostWindowId(2), HostWindowId(3)]);
    assert_eq!(plans[&HostWindowId(2)].0.surfaces(), &[SurfaceId(2)]);
    assert_eq!(plans[&HostWindowId(2)].1, CloseDecision::Defer);
    assert!(dock.is_admitted(primary));
    assert!(dock.is_admitted(HostWindowId(3)));
    assert_eq!(dock.window(SurfaceId(2)), Some(HostWindowId(2)));
}
