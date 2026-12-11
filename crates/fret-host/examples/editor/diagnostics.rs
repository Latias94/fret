use fret_base::ControlInputSnapshot;
use fret_canvas::{Painter2D, Stroke};
use fret_core::{
    DirtyFlags, InputDeviceId, InputEvent, InputResponse, NodeId, SurfaceOrigin, UiAction, UiCue,
    UiTree,
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_data::{DataStore, patch::MountedBlueprint};
use fret_devtools::{
    BatchTrace, DevTools, DevToolsAction, DevToolsError, DevToolsView, OverlayDescriptor,
    RouteKind, RouteTrace, TimingDevice,
};
use fret_host::session::HostedSurface;
use fret_render::{BorderWidths, ClipShape, Color, DrawCmd, DrawList, QuadPaint, Rect};
use fret_wgpu::BatchBreak;

#[path = "../../src/session/devtools_skin.rs"]
mod devtools_skin;

use super::set_value;

const OPEN_PATH: &str = "editor.devtools_open";

#[derive(Debug)]
pub(super) struct Diagnostics {
    pub(super) tools: DevTools,
    appearance: devtools_skin::Appearance,
    parent: NodeId,
    surface: Option<SurfaceOrigin>,
    marks: Vec<OverlayDescriptor>,
    painter: Painter2D,
    input: Option<ControlInputSnapshot>,
}

impl Diagnostics {
    pub(super) fn new(parent: NodeId) -> Self {
        Self {
            tools: DevTools::default(),
            appearance: devtools_skin::Appearance::default(),
            parent,
            surface: None,
            marks: Vec::new(),
            painter: Painter2D::new(),
            input: None,
        }
    }

    pub(super) fn toggle(
        &mut self,
        ui: &mut HostedSurface,
        mounts: &mut [&mut MountedBlueprint],
    ) -> std::result::Result<(), DevToolsError> {
        if self.tools.is_open() {
            self.tools.close(&mut ui.tree, &mut ui.store, mounts)?;
            self.closed(ui);
        } else {
            self.appearance.open(
                &mut self.tools,
                &mut ui.tree,
                &mut ui.store,
                ui.root,
                self.parent,
            )?;
            self.surface = Some(SurfaceOrigin {
                tree: ui.tree.id(),
                root: ui.root,
            });
            set_value(&mut ui.store, OPEN_PATH, true.into());
        }
        Ok(())
    }

    fn closed(&mut self, ui: &mut HostedSurface) {
        set_value(&mut ui.store, OPEN_PATH, false.into());
        if let Some(surface) = self.surface.take() {
            ui.tree.mark_dirty(surface.root, DirtyFlags::PAINT);
        }
        self.marks.clear();
        self.input = None;
    }

    /// Intercept input on the inspected surface before any editor controller dispatches it.
    /// Call even when the panel is closed so DevTools can consume a paired release.
    pub(super) fn pick_input(
        &mut self,
        ui: &mut HostedSurface,
        mounts: &mut [&mut MountedBlueprint],
        device: InputDeviceId,
        event: &InputEvent,
    ) -> std::result::Result<bool, DevToolsError> {
        self.input = None;
        let picked = self.tools.pick_input_for_device(
            &mut ui.tree,
            &mut ui.store,
            mounts,
            ui.root,
            device,
            event,
        )?;
        if !picked {
            self.input = self.tools.capture_input(&ui.tree, event);
        }
        Ok(picked)
    }

    pub(super) fn route_input(
        &mut self,
        ui: &mut HostedSurface,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> std::result::Result<(), DevToolsError> {
        if let Some(snapshot) = self.input.take() {
            self.tools
                .route_input(&mut ui.tree, &mut ui.store, event, snapshot, response)?;
        }
        Ok(())
    }

    pub(super) fn record_input(
        &mut self,
        ui: &HostedSurface,
        event: &InputEvent,
        response: &InputResponse,
    ) {
        let Some(tap) = self.tools.event_tap() else {
            return;
        };
        let surface = SurfaceOrigin {
            tree: ui.tree.id(),
            root: ui.root,
        };
        tap.record_input(surface, event, response);
        if let Some(target) = response.target {
            let kind = match *event {
                InputEvent::PointerDown { id, .. }
                | InputEvent::PointerUp { id, .. }
                | InputEvent::PointerMove { id, .. }
                | InputEvent::Wheel { id, .. }
                | InputEvent::TrackpadScroll { id, .. }
                | InputEvent::Pinch { pointer: id, .. }
                | InputEvent::PointerCancel { id } => {
                    if ui
                        .tree
                        .pointer_capture(id)
                        .is_some_and(|capture| capture.target == target)
                    {
                        RouteKind::PointerCapture
                    } else {
                        RouteKind::HitTest
                    }
                }
                InputEvent::KeyDown { .. }
                | InputEvent::KeyUp { .. }
                | InputEvent::TextCommit(_)
                | InputEvent::ImePreedit { .. } => RouteKind::Focus,
                _ => RouteKind::Host,
            };
            tap.record_route(RouteTrace {
                surface,
                target: Some(target),
                seat: response.seat,
                kind,
                consumed: response.consumed,
            });
        }
    }

    pub(super) fn record_action(&mut self, store: &DataStore, action: &UiAction) {
        if let Some(tap) = self.tools.event_tap() {
            tap.record_action(store, action);
        }
    }

    pub(super) fn record_cues(&mut self, cues: &[UiCue]) {
        if let (Some(surface), Some(tap)) = (self.surface, self.tools.event_tap()) {
            for cue in cues {
                tap.record_cue(surface, cue);
            }
        }
    }

    pub(super) fn record_batches(&mut self, batches: impl IntoIterator<Item = BatchBreak>) {
        if !self.tools.wants_batch_trace() {
            return;
        }
        self.tools
            .record_batches(batches.into_iter().map(|batch| BatchTrace {
                rect: batch.bounds,
                instance_start: batch.instance_start,
                reason: batch.reason,
            }));
    }

    pub(super) fn handle_action(
        &mut self,
        ui: &mut HostedSurface,
        mounts: &mut [&mut MountedBlueprint],
        action: &UiAction,
    ) -> std::result::Result<bool, DevToolsError> {
        let handled = self
            .tools
            .handle_action(&mut ui.tree, &mut ui.store, mounts, action)?;
        if handled == DevToolsAction::Closed {
            self.closed(ui);
        }
        Ok(handled != DevToolsAction::Forward)
    }

    /// Sync after the subject mounts flush and after layout when the element viewport changes.
    pub(super) fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
    ) -> std::result::Result<(), DevToolsError> {
        let Some(surface) = self.surface else {
            return Ok(());
        };
        self.appearance
            .refresh(&mut self.tools, tree, store, surface.root, mounts)?;
        self.tools.sync(tree, store, mounts)?;
        let marks = self.tools.overlay_descriptors(tree, store);
        if marks != self.marks {
            self.marks = marks;
            tree.mark_dirty(surface.root, DirtyFlags::PAINT);
        }
        Ok(())
    }

    fn perf_plot(&self) -> Option<NodeId> {
        (!self.tools.is_picking() && self.tools.view() == Some(DevToolsView::Perf))
            .then(|| self.tools.parts().map(|parts| parts.perf_plot))
            .flatten()
    }
}

impl PaintOverlay for Diagnostics {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        let surface = self.surface?;
        (surface.root == node && !self.marks.is_empty()
            || self.perf_plot() == Some(node)
                && self
                    .tools
                    .perf_history()
                    .is_some_and(|history| history.is_available()))
        .then_some(bounds)
    }

    fn paint(&mut self, tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        let bounds = context.bounds;
        if self
            .surface
            .is_some_and(|surface| surface.root == context.node)
        {
            out.push(DrawCmd::PushClip(ClipShape::rect(bounds)));
            for mark in &self.marks {
                if let Some(color) = mark.color {
                    out.push_quad(
                        mark.rect,
                        Color::TRANSPARENT,
                        BorderWidths::all(1.0),
                        context.opacity,
                        QuadPaint {
                            border_color: color,
                            ..QuadPaint::default()
                        },
                    );
                }
            }
            out.push(DrawCmd::PopClip);
        } else if self.perf_plot() == Some(context.node)
            && let Some(history) = self.tools.perf_history()
            && let Some(style) = tree.style(context.node)
        {
            let series = history.series();
            let height = bounds.height / series.len().max(1) as f32;
            self.painter.clear();
            for (index, series) in series.into_iter().enumerate() {
                let color = match series.device {
                    TimingDevice::Cpu => style.text_color,
                    TimingDevice::Gpu => style.border_color,
                };
                let band = Rect::new(
                    bounds.x,
                    bounds.y + index as f32 * height,
                    bounds.width,
                    height,
                );
                history.paint_sparkline(
                    series,
                    band,
                    Stroke {
                        width: height.min(1.0),
                        color: color.modulate_alpha(context.opacity),
                    },
                    &mut self.painter,
                );
            }
            out.push(DrawCmd::PushClip(ClipShape::rect(bounds)));
            self.painter.emit_draw_list(out, 0.35);
            out.push(DrawCmd::PopClip);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        ChangeSource, EventKind, PointerButton, PointerId,
        layout::{LayoutPass, ViewportMetrics},
        semantics::SemanticsFlags,
    };
    use fret_data::{ColorScheme, SurfaceEnvironment, parse_blueprint, patch::mount_blueprint};
    use fret_devtools::{ActionKind, EventFilter, EventTrace, InputKind};

    struct Scene {
        ui: HostedSurface,
        subject: MountedBlueprint,
        diagnostics: Diagnostics,
    }

    impl Scene {
        fn new() -> Self {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            set_value(&mut store, OPEN_PATH, false.into());
            let subject = mount_blueprint(
                &mut tree,
                &mut store,
                parse_blueprint(
                    r#"
                    @fret(1)

                    extern readonly devtools_open: Bool? = "editor.devtools_open"
                    action fixture_activate() = "fixture.activate"
                    export component DiagnosticScene() {
                        col(w: 100vw, h: 100vh) {
                            button(key: "subject", w: 112dp, h: 24dp, a11y_label: "Subject") {
                                on click => emit fixture_activate()
                            }
                            host_slot &devtools_slot(
                                key: "devtools_slot", w: .fill, h: 1fr,
                                display: devtools_open == true ? .auto : .none,
                            )
                        }
                    }
                    "#,
                )
                .unwrap(),
                "DiagnosticScene",
                None,
            )
            .unwrap();
            let root = subject.root();
            let ui = HostedSurface::new(tree, store, fret_base::BaseRuntime::default(), root);
            let diagnostics = Diagnostics::new(super::super::find(&ui, "devtools_slot").unwrap());
            let mut scene = Self {
                ui,
                subject,
                diagnostics,
            };
            scene
                .diagnostics
                .toggle(&mut scene.ui, &mut [&mut scene.subject])
                .unwrap();
            scene.sync();
            scene
        }

        fn viewport() -> ViewportMetrics {
            ViewportMetrics::new([560.0, 360.0])
        }

        fn sync(&mut self) {
            self.sync_at(Self::viewport());
        }

        fn sync_at(&mut self, viewport: ViewportMetrics) {
            self.subject
                .flush(&mut self.ui.tree, &mut self.ui.store)
                .unwrap();
            self.diagnostics
                .sync(
                    &mut self.ui.tree,
                    &mut self.ui.store,
                    &mut [&mut self.subject],
                )
                .unwrap();
            self.ui.tree.layout(LayoutPass::new(viewport));
            self.diagnostics
                .sync(
                    &mut self.ui.tree,
                    &mut self.ui.store,
                    &mut [&mut self.subject],
                )
                .unwrap();
        }

        fn control(&self, key: &str) -> NodeId {
            self.ui
                .tree
                .find_by_key(self.diagnostics.tools.root().unwrap(), key)
                .unwrap_or_else(|| panic!("missing Studio DevTools control `{key}`"))
        }

        fn click(&mut self, key: &str) {
            let node = self.control(key);
            let action = self.trigger(node);
            assert!(
                self.diagnostics
                    .handle_action(&mut self.ui, &mut [&mut self.subject], &action)
                    .unwrap()
            );
            self.sync();
        }

        fn trigger(&mut self, node: NodeId) -> UiAction {
            assert!(
                self.ui
                    .tree
                    .trigger(node, &EventKind::Click, ChangeSource::Mouse)
            );
            let [action] = self
                .ui
                .store
                .drain_actions(&mut self.ui.tree)
                .try_into()
                .unwrap();
            action
        }

        fn rendered_event_count(&self) -> usize {
            let root = self.diagnostics.tools.parts().unwrap().events;
            let mut pending = vec![root];
            let mut count = 0;
            while let Some(node) = pending.pop() {
                count += usize::from(self.ui.tree.key(node) == Some("event_row"));
                pending.extend(self.ui.tree.children(node));
            }
            count
        }
    }

    #[test]
    fn diagnostic_skin_switches_all_five_views_and_inherits_surface_theme() {
        let mut scene = Scene::new();
        let parts = scene.diagnostics.tools.parts().unwrap();
        let subject = scene.ui.tree.find_by_key(scene.ui.root, "subject").unwrap();
        let row = scene.diagnostics.tools.element_row_root(subject).unwrap();
        let inspect = scene.ui.tree.find_by_key(row, "inspect_node").unwrap();
        let action = scene.trigger(inspect);
        assert!(
            scene
                .diagnostics
                .handle_action(&mut scene.ui, &mut [&mut scene.subject], &action)
                .unwrap()
        );
        assert_eq!(scene.diagnostics.tools.selected(), Some(subject));

        for view in DevToolsView::ALL {
            scene.click(&format!("show_{}", view.name()));
            assert_eq!(scene.diagnostics.tools.view(), Some(view));
            for pane in DevToolsView::ALL {
                assert_eq!(
                    scene
                        .ui
                        .tree
                        .semantic_flags(parts.pane(pane))
                        .contains(SemanticsFlags::HIDDEN),
                    pane != view,
                );
            }
        }

        scene.click("show_elements");
        for (scheme, high_contrast, panel, row_ink) in [
            (ColorScheme::Dark, false, "#171c26", "#eff3fa"),
            (ColorScheme::Light, false, "#ececef", "#192238"),
            (ColorScheme::Dark, true, "#111114", "#ffffff"),
        ] {
            let mut environment = SurfaceEnvironment::new(Scene::viewport(), 96.0, 1.0);
            environment.color_scheme = Some(scheme);
            environment.high_contrast = high_contrast;
            scene
                .ui
                .store
                .set_surface_environment(&scene.ui.tree, scene.ui.root, environment);
            scene.sync();
            let tools = &scene.diagnostics.tools;
            let parts = tools.parts().unwrap();
            let row = tools.element_row_root(subject).unwrap();
            let button = scene.ui.tree.find_by_key(row, "inspect_node").unwrap();
            let caption = scene.ui.tree.children(button)[0];
            assert_eq!(
                scene.ui.tree.style(parts.panel).unwrap().background,
                Color::from_hex(panel).unwrap()
            );
            assert_eq!(
                scene.ui.tree.style(caption).unwrap().text_color,
                Color::from_hex(row_ink).unwrap()
            );
            assert_eq!(tools.view(), Some(DevToolsView::Elements));
            assert_eq!(tools.selected(), Some(subject));
        }

        let viewport = ViewportMetrics::new([960.0, 880.0]);
        let environment = SurfaceEnvironment::new(viewport, 96.0, 2.0);
        scene
            .ui
            .store
            .set_surface_environment(&scene.ui.tree, scene.ui.root, environment);
        scene.sync_at(viewport);
        scene.ui.tree.layout(LayoutPass::new(viewport));
        let tools = &scene.diagnostics.tools;
        let first = tools.element_row_root(scene.ui.root).unwrap();
        let canvas = scene.ui.tree.parent(first).unwrap();
        let first_item = scene.ui.tree.children(first)[0];
        let first = scene.ui.tree.bounds(first).unwrap();
        let second = scene
            .ui
            .tree
            .children(canvas)
            .iter()
            .filter_map(|&node| scene.ui.tree.bounds(node))
            .filter(|row| row.y > first.y)
            .min_by(|a, b| a.y.total_cmp(&b.y))
            .unwrap();
        assert_eq!(first.height, 48.0);
        assert_eq!(scene.ui.tree.bounds(first_item).unwrap().height, 48.0);
        assert_eq!(second.y - first.y, 48.0);
        assert_eq!(second.height, 48.0);
    }

    #[test]
    fn diagnostic_event_trace_records_input_routes_and_actions() {
        let mut scene = Scene::new();
        scene.click("show_events");
        let subject = scene.ui.tree.find_by_key(scene.ui.root, "subject").unwrap();
        let bounds = scene.ui.tree.bounds(subject).unwrap();
        let event = InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: [bounds.x + 1.0, bounds.y + 1.0],
            button: PointerButton::Primary,
        };
        let response = scene
            .ui
            .tree
            .dispatch(scene.ui.root, event.clone(), Default::default());
        assert_eq!(response.target, Some(subject));
        scene.diagnostics.record_input(&scene.ui, &event, &response);
        let action = scene.trigger(subject);
        scene.diagnostics.record_action(&scene.ui.store, &action);
        assert!(
            !scene
                .diagnostics
                .handle_action(&mut scene.ui, &mut [&mut scene.subject], &action)
                .unwrap()
        );
        scene.sync();

        let log = scene.diagnostics.tools.event_log().unwrap();
        let traces: Vec<_> = log
            .records(EventFilter::All)
            .map(|entry| entry.trace)
            .collect();
        assert!(matches!(traces.as_slice(), [
            EventTrace::Input { kind: InputKind::PointerDown, target: Some(target), .. },
            EventTrace::Route(RouteTrace { target: Some(route), kind: RouteKind::PointerCapture, .. }),
            EventTrace::Action { kind: ActionKind::Trigger(_), source: Some(source), .. },
        ] if *target == subject && *route == subject && *source == subject));
        assert_eq!(log.dropped(), 0);
        assert_eq!(scene.rendered_event_count(), 3);
        scene.click("filter_routing");
        assert_eq!(scene.rendered_event_count(), 1);

        scene.click("pause_events");
        scene.diagnostics.record_action(&scene.ui.store, &action);
        let log = scene.diagnostics.tools.event_log().unwrap();
        assert!(log.is_paused());
        assert_eq!(log.records(EventFilter::All).count(), 3);
        let panel = scene.diagnostics.tools.root().unwrap();
        let slot = scene.diagnostics.parent;
        assert!(scene.ui.tree.bounds(slot).unwrap().height > 0.0);
        scene.click("close");
        assert!(scene.ui.tree.kind(panel).is_none());
        assert!(scene.diagnostics.tools.event_log().is_none());
        assert!(scene.ui.tree.observer().is_none());
        assert!(!scene.ui.tree.eligibility(slot).is_painted());
    }
}
