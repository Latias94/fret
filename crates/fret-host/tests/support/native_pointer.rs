use super::{
    HostedSurface, SurfaceCoordinates, TouchPositions, refresh_input_layout, surface_input,
};
use crate::dock::SurfaceId;
use crate::session::{HostApp, frame_input};
use fret_core::input::PointerPhase;
use fret_core::layout::{AvailableSpace, Length, Size};
use fret_core::text::ResolvedTextStyle;
use fret_core::{NodeId, NodeKind, NodeStyle, PointerButton, PointerId, UiTree, UiValue};
use fret_widgets::primitives::{DragNumber, NumberRange, Primitive, Widgets};
use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, Touch, TouchPhase};

#[test]
fn native_coordinates_normalize_invalid_scales_before_hit_testing() {
    for dpi in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e-40] {
        let coordinates = SurfaceCoordinates::new([200, 100], dpi, 2.0);
        assert_eq!(coordinates.scale(), 2.0);
        assert_eq!(coordinates.logical([12.0, 24.0]), [6.0, 12.0]);
        assert_eq!(coordinates.surface().logical_size(), (100.0, 50.0));
    }
    let saturated = SurfaceCoordinates::new([200, 100], 1e30, 1e30);
    assert_eq!(saturated.scale(), 1.0);
    assert_eq!(saturated.surface().logical_size(), (200.0, 100.0));
}

#[test]
fn touches_report_independent_scaled_deltas_and_drive_a_number_scrub() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut widgets = Widgets::default();
    let number = widgets
        .spawn(
            &mut tree,
            Some(root),
            Primitive::DragNumber(DragNumber {
                value: UiValue::F64(4.0),
                range: NumberRange::Float {
                    min: 0.0,
                    max: 100.0,
                },
                speed: 1.0,
                path: None,
                format: Default::default(),
            }),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(60.0);
                style.height = Length::Px(30.0);
            }),
        )
        .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), widgets, root);
    let coordinates = SurfaceCoordinates::new([200, 200], 2.0, 1.0);
    ui.layout(coordinates.surface());
    let touch = |id, phase, x, y| Touch {
        device_id: DeviceId::dummy(),
        phase,
        location: PhysicalPosition::new(x, y),
        force: None,
        id,
    };
    let mut positions = TouchPositions::default();
    let start = positions
        .route(coordinates, touch(1, TouchPhase::Started, 20.0, 20.0))
        .unwrap();
    assert_eq!(
        surface_input(&mut ui, &start, |_| None).target,
        Some(number)
    );
    positions.route(coordinates, touch(2, TouchPhase::Started, 100.0, 100.0));
    let moved = positions
        .route(coordinates, touch(1, TouchPhase::Moved, 38.0, 22.0))
        .unwrap();
    assert_eq!(
        moved,
        PointerPhase::Move([9.0, 1.0]).at(PointerId::Touch(1), [19.0, 11.0])
    );
    let response = surface_input(&mut ui, &moved, |_| None);
    assert!(response.consumed);
    assert_eq!(response.pointer_lock, None);
    assert_eq!(
        ui.tree
            .semantic_node(number)
            .unwrap()
            .numeric
            .unwrap()
            .value,
        13.0
    );
    let other = positions
        .route(coordinates, touch(2, TouchPhase::Moved, 96.0, 104.0))
        .unwrap();
    assert_eq!(
        other,
        PointerPhase::Move([-2.0, 2.0]).at(PointerId::Touch(2), [48.0, 52.0])
    );
    for (id, phase) in [(1, TouchPhase::Ended), (2, TouchPhase::Cancelled)] {
        assert!(
            positions
                .route(coordinates, touch(id, phase, 38.0, 22.0))
                .is_some()
        );
        assert!(
            positions
                .route(coordinates, touch(id, TouchPhase::Moved, 39.0, 22.0))
                .is_none()
        );
    }
}

#[test]
fn resized_surface_measures_custom_height_before_routing_pointer_input() {
    use fret_core::PointerFilter;

    struct App(NodeId);
    impl HostApp for App {
        fn measure(
            &mut self,
            surface: SurfaceId,
            node: NodeId,
            _: &NodeKind,
            _: ResolvedTextStyle<'_>,
            _: Size<Option<f32>>,
            available: Size<AvailableSpace>,
        ) -> Size<f32> {
            assert_eq!(surface, SurfaceId::ROOT);
            assert_eq!(node, self.0);
            let width = available.width.into_option().unwrap_or(0.0);
            Size {
                width,
                height: width * 0.5,
            }
        }
    }

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    let button = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(50.0);
        }),
    );
    tree.append_child(root, button).unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut app = App(button);
    let old = SurfaceCoordinates::new([100, 100], 1.0, 1.0);
    ui.layout_with_app(
        SurfaceId::ROOT,
        frame_input(root, old.surface(), 0.0),
        &mut app,
    );
    assert_eq!(ui.tree.bounds(button).unwrap().height, 25.0);
    let point = [90.0, 35.0];
    assert_eq!(ui.tree.hit_test(root, [point[0], point[1]]), None);
    let resized = SurfaceCoordinates::new([200, 100], 1.0, 1.0);
    let input = frame_input(root, resized.surface(), 0.0);
    let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point);
    refresh_input_layout(&mut ui, &down, SurfaceId::ROOT, input, &mut app).unwrap();
    assert_eq!(surface_input(&mut ui, &down, |_| None).target, Some(button));
    let bounds = ui.tree.bounds(button).unwrap();
    assert_eq!([bounds.width, bounds.height], [100.0, 50.0]);
    let up = PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point);
    surface_input(&mut ui, &up, |_| None);
    ui.tree
        .node_mut(button)
        .and_then(|mut node| node.edit_style(|style| style.width = Length::Px(40.0)))
        .unwrap();
    refresh_input_layout(&mut ui, &down, SurfaceId::ROOT, input, &mut app).unwrap();
    let response: fret_core::InputResponse = surface_input(&mut ui, &down, |_| None);
    assert!(!response.consumed);
}
