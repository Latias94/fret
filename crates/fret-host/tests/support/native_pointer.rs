use super::{HostedSurface, SurfaceCoordinates, TouchPositions, cursor_icon, surface_input};
use crate::SurfaceId;
use crate::session::{HostApp, LockOwner, frame_input, native_fonts, window::apply_cursor_lock};
use fret_base::BaseRuntime;
use fret_core::input::PointerPhase;
use fret_core::layout::{AvailableSpace, Length, Size};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{CursorIcon, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, UiTree};
use fret_data::{DataStore, parse_blueprint};
use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, Touch, TouchPhase};
use winit::window::CursorGrabMode;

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

fn number_surface() -> (HostedSurface, NodeId, SurfaceCoordinates) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
    @fret(1)

    template Surface {
        box {
            flex-direction: "column"
            drag_number {
                default-value: 4.0
                min: 0
                max: 100
                drag-speed: 1
                width: 60px
                height: 30px
                box &handle @part(handle) {
                    key: "handle"
                    width: 30px
                    height: 30px
                }
                text_input @part(input) {
                    width: 30px
                    height: 30px
                }
            }
        }
    }
    "#,
            )
            .unwrap(),
            "Surface",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let number = tree.find_by_key(root, "handle").unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let mut text = native_fonts();
    let coordinates = SurfaceCoordinates::new([200, 200], 2.0, 1.0);
    ui.layout(coordinates.surface(), &mut text);
    (ui, number, coordinates)
}

#[test]
fn mouse_scrub_grabs_the_pointer_and_keeps_the_native_resize_cursor_visible() {
    let (mut ui, number, _) = number_surface();
    let pointer = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Primary).at(pointer, [10.0, 10.0]);
    assert_eq!(surface_input(&mut ui, &down, |_| None).target, Some(number));
    let moved = PointerPhase::Move([8.0, 0.0]).at(pointer, [18.0, 10.0]);
    assert_eq!(
        surface_input(&mut ui, &moved, |_| None).pointer_lock,
        Some(true)
    );
    assert_eq!(
        cursor_icon(ui.tree.cursor_icon(pointer)),
        Some(winit::window::CursorIcon::Grabbing)
    );
    assert_eq!(ui.tree.cursor_icon(pointer), CursorIcon::Grabbing);

    let mut grabs = Vec::new();
    let mut visibility = Vec::new();
    let mut current = LockOwner::None;
    let mut grab = |mode| {
        grabs.push(mode);
        true
    };
    assert!(apply_cursor_lock(
        &mut current,
        LockOwner::FretWidget,
        ui.tree.pointer_lock_hides_cursor(pointer),
        &mut grab,
        |visible| visibility.push(visible),
    ));
    let up = PointerPhase::Up(PointerButton::Primary).at(pointer, [18.0, 10.0]);
    assert_eq!(
        surface_input(&mut ui, &up, |_| None).pointer_lock,
        Some(false)
    );
    assert!(apply_cursor_lock(
        &mut current,
        LockOwner::None,
        true,
        &mut grab,
        |visible| visibility.push(visible)
    ));
    assert!(apply_cursor_lock(
        &mut current,
        LockOwner::EngineFpsLook,
        false,
        &mut grab,
        |visible| visibility.push(visible)
    ));
    assert_eq!(
        grabs,
        [
            CursorGrabMode::Locked,
            CursorGrabMode::None,
            CursorGrabMode::Locked
        ]
    );
    assert_eq!(visibility, [true, true, false]);
}

#[test]
fn touches_report_independent_scaled_deltas_and_drive_a_number_scrub() {
    let (mut ui, number, coordinates) = number_surface();
    let touch = |id, phase, x, y| Touch {
        device_id: DeviceId::dummy(),
        phase,
        location: PhysicalPosition::new(x, y),
        force: None,
        id,
    };
    let mut positions = TouchPositions::default();
    let start = positions
        .route(
            coordinates.mapping(),
            touch(1, TouchPhase::Started, 20.0, 20.0),
        )
        .unwrap();
    assert_eq!(
        surface_input(&mut ui, &start, |_| None).target,
        Some(number)
    );
    positions.route(
        coordinates.mapping(),
        touch(2, TouchPhase::Started, 100.0, 100.0),
    );
    let crossed = positions
        .route(
            coordinates.mapping(),
            touch(1, TouchPhase::Moved, 38.0, 22.0),
        )
        .unwrap();
    assert_eq!(
        crossed,
        PointerPhase::Move([9.0, 1.0]).at(PointerId::Touch(1), [19.0, 11.0])
    );
    let response = surface_input(&mut ui, &crossed, |_| None);
    assert!(response.consumed);
    assert_eq!(response.pointer_lock, None);
    let value = |ui: &HostedSurface| {
        let id = ui.controls.part_owner(number).unwrap().control;
        ui.controls
            .state(id)
            .unwrap()
            .displayed_value()
            .as_f64()
            .unwrap()
    };
    assert_eq!(value(&ui), 13.0);

    let moved = positions
        .route(
            coordinates.mapping(),
            touch(1, TouchPhase::Moved, 56.0, 24.0),
        )
        .unwrap();
    assert_eq!(
        moved,
        PointerPhase::Move([9.0, 1.0]).at(PointerId::Touch(1), [28.0, 12.0])
    );
    let response = surface_input(&mut ui, &moved, |_| None);
    assert!(response.consumed);
    assert_eq!(response.pointer_lock, None);
    assert_eq!(value(&ui), 22.0);

    let other = positions
        .route(
            coordinates.mapping(),
            touch(2, TouchPhase::Moved, 96.0, 104.0),
        )
        .unwrap();
    assert_eq!(
        other,
        PointerPhase::Move([-2.0, 2.0]).at(PointerId::Touch(2), [48.0, 52.0])
    );
    for (id, phase, x, y) in [
        (1, TouchPhase::Ended, 56.0, 24.0),
        (2, TouchPhase::Cancelled, 96.0, 104.0),
    ] {
        assert!(
            positions
                .route(coordinates.mapping(), touch(id, phase, x, y))
                .is_some()
        );
        assert!(
            positions
                .route(
                    coordinates.mapping(),
                    touch(id, TouchPhase::Moved, x + 1.0, y)
                )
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
    let mut text = TextLayoutCache::new();
    let mut app = App(button);
    let old = SurfaceCoordinates::new([100, 100], 1.0, 1.0);
    ui.layout_with_app(
        SurfaceId::ROOT,
        frame_input(root, old.surface(), 0.0),
        &mut text,
        &mut app,
    );
    assert_eq!(ui.tree.bounds(button).unwrap().height, 25.0);
    let point = [90.0, 35.0];
    assert_eq!(ui.tree.hit_test(root, [point[0], point[1]]), None);
    let resized = SurfaceCoordinates::new([200, 100], 1.0, 1.0);
    let input = frame_input(root, resized.surface(), 0.0);
    let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point);
    ui.prepare_input_layout(SurfaceId::ROOT, &down, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(surface_input(&mut ui, &down, |_| None).target, Some(button));
    let bounds = ui.tree.bounds(button).unwrap();
    assert_eq!([bounds.width, bounds.height], [100.0, 50.0]);
    let up = PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point);
    surface_input(&mut ui, &up, |_| None);
    ui.tree
        .node_mut(button)
        .and_then(|mut node| node.edit_style(|style| style.width = Length::Px(40.0)))
        .unwrap();
    ui.prepare_input_layout(SurfaceId::ROOT, &down, input, &mut text, &mut app)
        .unwrap();
    let response: fret_core::InputResponse = surface_input(&mut ui, &down, |_| None);
    assert!(!response.consumed);
}
