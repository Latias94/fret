use dockspace::geometry::LogicalRect;
use dockspace::model::{
    DockspaceContainedLayout, DockspaceLayout, DockspaceNode, DockspaceRootLayout,
    DockspaceSurfaceLayout, FloatingPresentationId, ItemId, RootId, SurfaceId as DockSurfaceId,
};
use fret_core::{NodeKind, NodeStyle, UiTree, behaviors::KeepLifecycle};

use super::*;
use crate::session::HostConfig;
#[cfg(feature = "backend-wgpu")]
use crate::session::gpu::GpuOwnership;
use crate::{HostWindowId, SurfaceId};

const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
const DOCUMENT: SurfaceId = SurfaceId::ROOT;
const INACTIVE: SurfaceId = SurfaceId(2);
const FLOATING: SurfaceId = SurfaceId(3);

fn surface() -> HostedSurface {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    HostedSurface::new(tree, Default::default(), Default::default(), root)
}

fn layout(session: &mut HostSession) {
    for pane in [INACTIVE, FLOATING] {
        assert!(session.add_tab(pane, surface(), KeepLifecycle::Keep));
    }
    session
        .set_dockspace(
            DockspaceLayout::new([DockspaceSurfaceLayout::new(
                DockSurfaceId::new(1),
                DockspaceRootLayout::new(
                    RootId::new(1),
                    DockspaceNode::tabs([ItemId::new(DOCUMENT.0), ItemId::new(INACTIVE.0)]),
                ),
            )
            .with_contained(DockspaceContainedLayout::new(
                FloatingPresentationId::new(1),
                DockspaceRootLayout::new(
                    RootId::new(2),
                    DockspaceNode::pane(ItemId::new(FLOATING.0)),
                ),
                LogicalRect::new(80.0, 60.0, 300.0, 200.0).unwrap(),
            ))])
            .unwrap(),
        )
        .unwrap();
}

#[test]
fn primary_close_plan_covers_hidden_tabs_and_contained_panes() {
    struct App;
    impl HostApp for App {}

    let mut session = HostSession::with_instance(
        HostConfig::default(),
        surface(),
        #[cfg(feature = "backend-wgpu")]
        GpuOwnership::Owned(Default::default()),
        #[cfg(feature = "backend-wgpu")]
        None,
    );
    layout(&mut session);

    let mut driver = Driver {
        session,
        app: App,
        check_popup_lifetimes: false,
        #[cfg(feature = "backend-wgpu")]
        gpu_recovery: Default::default(),
    };
    let plan = driver.make_close_plan(PRIMARY, driver.session.window_surfaces(PRIMARY));
    assert_eq!(plan.window(), PRIMARY);
    assert_eq!(plan.surfaces(), [DOCUMENT, INACTIVE, FLOATING]);
    assert_eq!(driver.session.window_for_surface(FLOATING), Some(PRIMARY));
}

#[cfg(feature = "backend-cpu")]
impl Driver<()> {
    pub(in crate::session) fn native_modal_blocks_background_close(
        events: &dyn ActiveEventLoop,
        proxy: &crate::session::HostEventProxy,
    ) {
        use fret_core::behaviors::{Layer, LayerKind};

        #[derive(Default)]
        struct App(Vec<(HostWindowId, CloseReason)>);
        impl HostApp for App {
            fn on_close(&mut self, plan: &ClosePlan, reason: CloseReason) -> CloseDecision {
                self.0.push((plan.window(), reason));
                CloseDecision::Defer
            }

            fn on_error(&mut self, window: HostWindowId, error: &str) {
                panic!("{window:?}: {error}");
            }
        }

        let mut session = Driver::<App>::native_test_session(surface());
        assert!(session.add_tab(FLOATING, surface(), KeepLifecycle::Keep));
        let config = session.config.clone();
        let mut driver = Driver::open_native_test_window(session, App::default(), events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        driver.native_test_command(
            events,
            HostCommand::OpenWindow {
                surface: FLOATING,
                config,
            },
        );
        let foreground = driver.session.window_for_surface(FLOATING).unwrap();
        driver.native_test_event(events, foreground, WindowEvent::RedrawRequested);
        let ui = &mut driver.session.surfaces.get_mut(&FLOATING).unwrap().0;
        let modal = ui.tree.spawn(NodeKind::Box, NodeStyle::default());
        ui.tree
            .open_layer(ui.root, Layer::new(modal, LayerKind::Modal))
            .unwrap();

        driver.native_test_event(events, PRIMARY, WindowEvent::CloseRequested);
        assert!(driver.app.0.is_empty());
        assert!(driver.session.exit_pending.is_none());
        assert!(!driver.session.exiting && !driver.session.windows[&PRIMARY].retiring);

        driver.native_test_command(events, HostCommand::Exit);
        assert_eq!(
            driver.app.0,
            [
                (PRIMARY, CloseReason::SessionExit),
                (foreground, CloseReason::SessionExit),
            ]
        );
        assert!(driver.session.exit_pending.is_some());
    }

    pub(in crate::session) fn native_close_approval(
        events: &dyn ActiveEventLoop,
        proxy: &crate::session::HostEventProxy,
    ) {
        struct App {
            pane_decision: CloseDecision,
            plans: Vec<(ClosePlan, CloseReason)>,
            destroyed: Vec<SurfaceId>,
            documents: Vec<Option<ActiveDocumentPane>>,
        }
        impl HostApp for App {
            fn on_close(&mut self, plan: &ClosePlan, reason: CloseReason) -> CloseDecision {
                self.plans.push((plan.clone(), reason));
                match reason {
                    CloseReason::Window => self.pane_decision,
                    CloseReason::SessionExit => CloseDecision::Defer,
                }
            }

            fn surface_role(&self, id: SurfaceId) -> SurfaceRole {
                if id == DOCUMENT {
                    SurfaceRole::Document
                } else {
                    SurfaceRole::Utility
                }
            }

            fn on_surface_destroyed(&mut self, id: SurfaceId, _: &mut HostedSurface) {
                self.destroyed.push(id);
            }

            fn active_document_context(&mut self, document: Option<ActiveDocumentPane>) {
                self.documents.push(document);
            }

            fn on_error(&mut self, window: HostWindowId, error: &str) {
                panic!("{window:?}: {error}");
            }
        }

        let mut session = Driver::<App>::native_test_session(surface());
        layout(&mut session);
        let app = App {
            pane_decision: CloseDecision::Cancel,
            plans: Vec::new(),
            destroyed: Vec::new(),
            documents: Vec::new(),
        };
        let mut driver = Driver::open_native_test_window(session, app, events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let pane = driver
            .session
            .dock
            .as_ref()
            .unwrap()
            .placement(DOCUMENT)
            .unwrap();
        driver.native_test_move(
            events,
            [pane.layout_bounds.x + 20.0, pane.layout_bounds.y + 20.0],
        );
        driver.native_test_button(events, winit::event::ElementState::Pressed);
        driver.native_test_button(events, winit::event::ElementState::Released);
        let document = Some(ActiveDocumentPane {
            window: PRIMARY,
            surface: DOCUMENT,
        });
        assert_eq!(driver.session.active_document_context(), document);

        driver.native_test_command(events, HostCommand::CloseTab(DOCUMENT));
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert_eq!(driver.app.plans.len(), 1);
        assert_eq!(driver.app.plans[0].1, CloseReason::Window);
        assert_eq!(driver.app.plans[0].0.surfaces(), [DOCUMENT]);
        assert!(driver.app.destroyed.is_empty());
        assert!(
            driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .placement(DOCUMENT)
                .is_some()
        );
        assert_eq!(driver.session.active_document_context(), document);

        driver.app.pane_decision = CloseDecision::Defer;
        driver.native_test_command(events, HostCommand::CloseTab(DOCUMENT));
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert_eq!(driver.app.plans.len(), 2);
        let (pane_plan, reason) = driver.app.plans[1].clone();
        assert_eq!(reason, CloseReason::Window);
        assert_eq!(pane_plan.surfaces(), [DOCUMENT]);
        assert!(
            driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .placement(DOCUMENT)
                .is_some()
        );

        driver.native_test_event(events, PRIMARY, WindowEvent::CloseRequested);
        assert_eq!(driver.app.plans.len(), 3);
        let (exit_plan, reason) = driver.app.plans[2].clone();
        assert_eq!(reason, CloseReason::SessionExit);
        assert_eq!(exit_plan.surfaces(), [DOCUMENT, INACTIVE, FLOATING]);
        driver.handle_host_event(
            events,
            HostEvent::ResolveClose {
                plan: pane_plan,
                decision: CloseDecision::Allow,
            },
        );
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert!(driver.app.destroyed.is_empty());
        assert_eq!(driver.session.active_document_context(), document);

        driver.handle_host_event(
            events,
            HostEvent::ResolveClose {
                plan: exit_plan,
                decision: CloseDecision::Cancel,
            },
        );
        assert!(driver.app.destroyed.is_empty());
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert_eq!(driver.app.plans.len(), 3);
        assert_eq!(driver.app.destroyed, [DOCUMENT]);
        assert_eq!(driver.app.documents, [document, None]);
        assert_eq!(driver.session.active_document_context(), None);
        assert!(driver.session.surfaces.contains_key(&INACTIVE));
        assert!(driver.session.surfaces.contains_key(&FLOATING));
        assert!(!driver.session.windows[&PRIMARY].retiring);
    }
}
