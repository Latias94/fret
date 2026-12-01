use fret_core::layout::{Length, ViewportMetrics};
use fret_core::paint::{PaintOverlay, PaintOverlayContext};
use fret_core::{
    CursorIcon, CursorResolver, InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PointerId,
    UiTree,
};
use fret_data::frame::SurfaceFrameInput;
use fret_render::{DrawCmd, DrawList, MaterialId, Rect};

use super::redraw_after_frame;
use crate::dock::SurfaceId;
use crate::session::driver::input::redraw_after_input;
use crate::session::{
    ClipboardService, HostApp, HostedSurface, RedrawPolicy, driver::drain_actions,
};

const SURFACE: SurfaceId = SurfaceId::ROOT;
const CONTENT: MaterialId = MaterialId(1);
const OVERLAY: MaterialId = MaterialId(2);

struct ExternalWidget {
    id: NodeId,
    payload: u8,
    resolve_cursor: Box<CursorResolver<'static>>,
}

impl PaintOverlay for ExternalWidget {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (node == self.id).then_some(bounds)
    }

    fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        out.push_material(context.bounds, OVERLAY, &[self.payload], context.opacity, 4);
    }
}

impl HostApp for ExternalWidget {
    fn paint_overlay(&mut self, _: SurfaceId) -> Option<&mut dyn PaintOverlay> {
        Some(self)
    }

    fn cursor_resolver(&self, _: SurfaceId) -> Option<&CursorResolver<'_>> {
        Some(&self.resolve_cursor)
    }

    fn on_actions(
        &mut self,
        _: SurfaceId,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        _: &mut InputResponse,
        _: &mut ClipboardService,
    ) -> Vec<crate::session::HostCommand> {
        if matches!(event, Some(InputEvent::PointerMove { .. })) {
            self.payload += 1;
            ui.tree.request_anim_frame(self.id);
        }
        Vec::new()
    }
}

fn fixture() -> (HostedSurface, ExternalWidget, SurfaceFrameInput) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(30.0);
        }),
    );
    tree.spawn_child(
        root,
        NodeKind::custom(CONTENT),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(15.0);
            style.height = Length::Px(15.0);
        }),
    )
    .unwrap();
    let app = ExternalWidget {
        id: root,
        payload: 0,
        resolve_cursor: Box::new(move |id, [x, _]| {
            (id == root).then_some(if x < 40.0 {
                CursorIcon::Crosshair
            } else {
                CursorIcon::Grab
            })
        }),
    };
    let ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([100.0, 30.0]), 1.0, 0.016);
    (ui, app, input)
}

fn overlay_payload(ui: &HostedSurface) -> &[u8] {
    let list = ui.draw_list();
    let [
        DrawCmd::CustomMaterial {
            material: CONTENT, ..
        },
        DrawCmd::CustomMaterial {
            material: OVERLAY,
            payload,
            ..
        },
    ] = list.commands()
    else {
        panic!(
            "external overlay must paint after the retained child: {:?}",
            list.commands()
        );
    };
    list.material_payload(*payload).unwrap()
}

#[test]
fn external_widget_requests_one_on_demand_repaint_from_input_and_from_a_frame() {
    let (mut ui, mut app, input) = fixture();
    assert!(
        ui.step_with_app(SURFACE, input, &mut app)
            .unwrap()
            .repainted
    );
    assert_eq!(overlay_payload(&ui), &[0]);
    assert!(!redraw_after_frame(&mut ui.tree, RedrawPolicy::OnDemand));

    let event = InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: [10.0, 10.0],
        delta: [1.0, 0.0],
    };
    assert!(
        drain_actions(
            &mut app,
            &mut ClipboardService::default(),
            SURFACE,
            &mut ui,
            Some(&event),
            &mut InputResponse::default()
        )
        .is_empty()
    );
    assert!(!ui.tree.has_dirty_visuals());
    assert!(redraw_after_input(&ui.tree, false));

    assert!(ui.tree.take_anim_frame_request());
    assert!(
        ui.step_with_app(SURFACE, input, &mut app)
            .unwrap()
            .repainted
    );
    assert_eq!(overlay_payload(&ui), &[1]);
    assert!(!redraw_after_frame(&mut ui.tree, RedrawPolicy::OnDemand));

    app.payload = 2;
    ui.tree.request_anim_frame(ui.root);
    assert!(
        !ui.step_with_app(SURFACE, input, &mut app)
            .unwrap()
            .repainted
    );
    assert_eq!(overlay_payload(&ui), &[1]);
    assert!(redraw_after_frame(&mut ui.tree, RedrawPolicy::OnDemand));
    assert!(
        ui.step_with_app(SURFACE, input, &mut app)
            .unwrap()
            .repainted
    );
    assert_eq!(overlay_payload(&ui), &[2]);
    assert!(!redraw_after_frame(&mut ui.tree, RedrawPolicy::OnDemand));
    assert!(!redraw_after_input(&ui.tree, false));
}

#[test]
fn hosted_cursor_uses_application_coordinates_after_synthetic_hover() {
    let (mut ui, mut app, input) = fixture();
    let _ = ui.step_with_app(SURFACE, input, &mut app).unwrap();
    let _ = ui.tree.dispatch(
        ui.root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [65.0, 10.0],
            delta: [0.0, 0.0],
        },
        Default::default(),
    );
    assert_eq!(ui.cursor_with_app(SURFACE, &app), CursorIcon::Grab);
    ui.tree
        .node_mut(ui.root)
        .unwrap()
        .set_transform(fret_core::Transform2d {
            translate: [40.0, 0.0],
            ..Default::default()
        })
        .unwrap();
    let _ = ui.step_with_app(SURFACE, input, &mut app).unwrap();
    assert_eq!(ui.cursor_with_app(SURFACE, &app), CursorIcon::Crosshair);
}

#[test]
fn a_transferred_surface_retires_input_and_grafts_a_fresh_accessibility_tree() {
    use crate::a11y::{Accessibility, GraftTarget};
    use fret_core::{PointerButton, input::PointerCapture};

    let (mut ui, mut app, input) = fixture();
    let _ = ui.step_with_app(SURFACE, input, &mut app).unwrap();
    assert!(ui.tree.set_focus_in(ui.root, ui.root));
    assert!(ui.tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: ui.root,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    let project = |ui: &mut HostedSurface| {
        let mut a11y = Accessibility::default();
        a11y.set_active(true);
        let mut tree_id = None;
        a11y.update_if_active(
            &ui.tree,
            ui.root,
            &mut ui.text,
            GraftTarget {
                tree_id: ui.tree_id,
                scale: 1.0,
            },
            |update| {
                let update = update();
                if update.tree_id != accesskit::TreeId::ROOT {
                    assert!(tree_id.replace(update.tree_id).is_none());
                    assert!(update.tree.is_some());
                }
            },
        );
        tree_id.unwrap()
    };
    let prior = project(&mut ui);
    ui.suspend_for_transfer();
    assert_eq!(ui.focused, Some(ui.root));
    assert!(ui.tree.focused().is_none());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
    let grafted = project(&mut ui);
    assert_ne!(prior, grafted);
    assert_eq!(grafted, ui.tree_id);
}
