use super::{HostedSurface, anchor_bounds, popup_frame};
use crate::dock::{Dockspace, HostWindowId, PresentationOutcome, PresentationReceipt, SurfaceId};
use fret_core::behaviors::{Placement, PlacementSide};
use fret_core::layout::{Display, Length};
use fret_core::{NodeKind, NodeStyle, UiTree};
use fret_render::{Rect, UiSurface};
use winit::dpi::{PhysicalPosition, PhysicalSize};

#[test]
fn a_measured_popup_can_outgrow_its_owner_and_fit_a_negative_coordinate_monitor() {
    let working_area = Rect::new(-1600.0, 40.0, 1600.0, 850.0);
    let anchor = Rect::new(-480.0, 780.0, 65.0, 30.0);
    let placement = Placement {
        side: PlacementSide::Below,
        gap: 10.0,
        margin: 8.0,
        ..Default::default()
    };
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(340.0);
            style.height = Length::Px(90.0);
        }),
    );
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let scale = 1.25;
    ui.layout_with_placement(
        UiSurface::ScreenOverlay {
            width: working_area.width / scale,
            height: working_area.height / scale,
            scale_factor: scale,
        },
        Some(placement),
    );
    let measured = ui.tree.bounds(root).unwrap();
    let frame = popup_frame(
        anchor,
        [measured.width, measured.height],
        working_area,
        scale,
        placement,
    )
    .unwrap();
    assert_eq!(frame.position, PhysicalPosition::new(-480, 655));
    assert_eq!(frame.size, PhysicalSize::new(425, 112));
    assert!(
        frame.size.width > 300,
        "popup would be clipped to its owner's 300px client area"
    );
}

#[test]
fn anchor_must_stay_visible_on_the_original_surface() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchor = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, anchor).unwrap();
    let rect = Rect::new(40.0, 20.0, 100.0, 32.0);
    tree.set_bounds(anchor, rect);
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    assert_eq!(anchor_bounds(&ui, anchor), Some(rect));
    ui.tree
        .style_mut(root, |style| style.display = Display::None)
        .unwrap();
    assert_eq!(anchor_bounds(&ui, anchor), None);
    ui.tree
        .style_mut(root, |style| style.display = Display::Flex)
        .unwrap();
    ui.tree.append_child(other, anchor).unwrap();
    assert_eq!(anchor_bounds(&ui, anchor), None);
}

#[test]
fn dropped_popup_first_frame_does_not_admit_a_window_or_reserve_its_surface() {
    let mut dock = Dockspace::default();
    let surface = SurfaceId(4);
    let first = HostWindowId(2);
    let retry = HostWindowId(3);
    let ticket = dock.begin_presentation(surface, first).unwrap();
    assert!(dock.begin_retirement(first).is_none());
    assert!(matches!(
        dock.acknowledge(ticket, PresentationReceipt::Dropped(first)),
        Some(PresentationOutcome::Dropped)
    ));
    assert!(!dock.is_admitted(first));
    assert_eq!(dock.window(surface), None);
    let retirement = dock.begin_retirement(first).unwrap();
    assert!(dock.acknowledge_retirement(retirement));
    let ticket = dock.begin_presentation(surface, retry).unwrap();
    assert!(matches!(
        dock.acknowledge(ticket, PresentationReceipt::Presented(retry)),
        Some(PresentationOutcome::Presented {
            first_live: true,
            ..
        })
    ));
    assert_eq!(dock.window(surface), Some(retry));
}
