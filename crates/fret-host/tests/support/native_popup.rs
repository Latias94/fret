use super::{
    HostEnvironment, HostedSurface, InTreePopups, NativePopup, anchor_bounds,
    measurement_coordinates, popup_dismissals, popup_frame, present_popup,
};
use crate::dock::{
    ActiveDocumentPane, DockPlacement, Dockspace, HostWindowId, PresentationOutcome,
    PresentationReceipt, SurfaceId, SurfaceRole,
};
use crate::session::{
    HostApp, HostError, SurfaceCoordinates, UiSurfaceRuntime, driver::suspend_surface, frame_input,
};
use fret_core::behaviors::{KeepLifecycle, Layer, LayerKind, Placement, PlacementSide};
use fret_core::input::PointerPhase;
use fret_core::layout::{AvailableSpace, Display, Length, Size};
use fret_core::semantics::{SemanticsFlags, SemanticsNode};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{
    FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PointerButton,
    PointerId, UiTree,
};
use fret_data::patch::{MountedBlueprint, mount_blueprint};
use fret_data::{BlueprintError, DataStore, parse_blueprint};
use fret_render::{Color, Rect, UiSurface};
use winit::dpi::{PhysicalPosition, PhysicalSize};

#[test]
fn owner_dpi_repositions_the_popup_and_its_measured_size_wins_over_the_platform() {
    let origin = PhysicalPosition::new(100, 200);
    let anchor = Rect::new(40.0, 20.0, 40.0, 16.0);
    let area = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let [before, after] = [1.0, 1.5].map(|scale| {
        let coordinates = SurfaceCoordinates::new([800, 600], scale.into(), 1.0);
        popup_frame(
            coordinates
                .mapping()
                .physical_rect(anchor)
                .translated([origin.x as f32, origin.y as f32]),
            [100.0, 50.0],
            area,
            scale,
            Placement::default(),
        )
        .unwrap()
    });
    assert_eq!(before.position, PhysicalPosition::new(140, 236));
    assert_eq!(after.position, PhysicalPosition::new(160, 254));
    assert_eq!(before.size, PhysicalSize::new(100, 50));
    assert_eq!(after.size, PhysicalSize::new(150, 75));

    assert!(after.needs_resize(before, None));
    assert!(after.needs_resize(after, Some(PhysicalSize::new(160, 80))));
    assert!(!after.needs_resize(after, Some(after.size)));
    assert!(!after.needs_resize(after, None));
}

#[test]
fn a_measured_popup_can_outgrow_its_owner_and_fit_a_negative_coordinate_monitor() {
    const POPUP: SurfaceId = SurfaceId(4);
    struct App;
    impl HostApp for App {
        fn measure(
            &mut self,
            surface: SurfaceId,
            _: NodeId,
            _: &NodeKind,
            _: ResolvedTextStyle<'_>,
            _: Size<Option<f32>>,
            available: Size<AvailableSpace>,
        ) -> Size<f32> {
            assert_eq!(surface, POPUP);
            let width = available.width.into_option().unwrap_or(0.0);
            Size {
                width,
                height: width * 0.25 + 5.0,
            }
        }
    }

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
        }),
    );
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    let scale = 1.25;
    let request = NativePopup {
        owner: HostWindowId::PRIMARY,
        surface: POPUP,
        anchor: root,
        placement,
        working_area: None,
        fallback_root: root,
    };
    let frame = request
        .measure(
            &mut ui,
            &mut App,
            anchor,
            working_area,
            (
                &HostEnvironment::default(),
                measurement_coordinates(working_area, scale.into(), 1.0),
            ),
            &mut text,
        )
        .unwrap();
    assert_eq!(frame.position, PhysicalPosition::new(-480, 655));
    assert_eq!(frame.size, PhysicalSize::new(425, 112));
    assert!(
        frame.size.width > 300,
        "popup would be clipped to its owner's 300px client area"
    );

    let narrow_area = Rect::new(-780.0, 40.0, 400.0, 850.0);
    let frame = request
        .measure(
            &mut ui,
            &mut App,
            anchor,
            narrow_area,
            (
                &HostEnvironment::default(),
                measurement_coordinates(narrow_area, scale.into(), 1.0),
            ),
            &mut text,
        )
        .unwrap();
    assert_eq!(frame.size, PhysicalSize::new(380, 101));
    let input = request.frame_input(root, narrow_area, scale, 0.0);
    ui.step_with_app(POPUP, input, &mut text, &mut App).unwrap();
    assert_eq!(ui.tree.bounds(root), Some(Rect::new(0.0, 0.0, 304.0, 81.0)));
}

#[test]
fn popup_measurement_flushes_conditional_content_before_sizing() {
    const POPUP: SurfaceId = SurfaceId(4);
    struct App {
        mount: MountedBlueprint,
        fail_next: bool,
    }
    impl HostApp for App {
        fn flush_surface_mounts(
            &mut self,
            surface: SurfaceId,
            runtime: &mut UiSurfaceRuntime<'_>,
        ) -> Result<(), BlueprintError> {
            assert_eq!(surface, POPUP);
            if std::mem::take(&mut self.fail_next) {
                return Err(BlueprintError::new(
                    Default::default(),
                    "popup refresh failed",
                ));
            }
            runtime.flush([&mut self.mount])
        }
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let expanded = store.key::<bool>("expanded");
    assert!(store.set_typed(expanded, false));
    let source = parse_blueprint(
        r#"template Popup {
            box flex-direction="column" {
                box width=32 height=20
                if "{expanded && $env.dpi == 1.25}" {
                    box width=96 height=40
                }
            }
        }"#,
    )
    .unwrap();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Popup", None).unwrap();
    let root = mount.root();
    let mut app = App {
        mount,
        fail_next: false,
    };
    let mut ui = HostedSurface::new(tree, store, Default::default(), root);
    let mut text = TextLayoutCache::new();
    let request = NativePopup {
        owner: HostWindowId::PRIMARY,
        surface: POPUP,
        anchor: root,
        placement: Placement::default(),
        working_area: None,
        fallback_root: root,
    };
    let area = Rect::new(0.0, 0.0, 500.0, 300.0);
    let anchor = Rect::new(40.0, 30.0, 20.0, 10.0);
    let preferences = HostEnvironment::default();
    let content = ui.tree.children(root)[0];
    for (value, size) in [
        (true, PhysicalSize::new(120, 75)),
        (false, PhysicalSize::new(40, 25)),
    ] {
        assert!(ui.store.set_typed(expanded, value));
        let coords = measurement_coordinates(area, 1.25, 1.0);
        if !value {
            let previous = ui.tree.bounds(root);
            app.fail_next = true;
            assert!(matches!(
                request.measure(&mut ui, &mut app, anchor, area, (&preferences, coords), &mut text),
                Err(HostError::Blueprint(error)) if error.message == "popup refresh failed"
            ));
            assert_eq!(ui.tree.bounds(root), previous);
            assert_eq!(ui.tree.children(content).len(), 2);
        }
        let frame = request
            .measure(
                &mut ui,
                &mut app,
                anchor,
                area,
                (&preferences, coords),
                &mut text,
            )
            .unwrap();
        assert_eq!(frame.size, size);
        let client = SurfaceCoordinates::new([size.width, size.height], 1.25, 1.0);
        let mut input = frame_input(root, client.surface(), 0.0);
        preferences.sync(POPUP, &mut ui, &mut app, &mut input, client);
        ui.step_with_app(POPUP, input, &mut text, &mut app).unwrap();
        let path = ui
            .store
            .surface_environment_path(ui.tree.id(), root, "$env.vw")
            .unwrap();
        assert_eq!(
            ui.store.get(path),
            Some(&fret_data::UiValue::F64(f64::from(size.width) / 1.25))
        );
    }
}

#[test]
fn anchor_must_stay_visible_on_the_original_surface() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchor = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, anchor).unwrap();
    let rect = Rect::new(40.0, 20.0, 100.0, 32.0);
    tree.node_mut(anchor)
        .and_then(|mut node| node.set_bounds(rect))
        .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    assert_eq!(anchor_bounds(&ui, anchor), Some(rect));
    let removed = ui
        .tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    ui.tree.node_mut(removed).unwrap().set_bounds(rect).unwrap();
    assert_eq!(anchor_bounds(&ui, removed), Some(rect));
    assert!(ui.tree.remove_subtree(removed));
    assert_eq!(anchor_bounds(&ui, removed), None);

    ui.tree
        .node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
        .unwrap();
    assert_eq!(anchor_bounds(&ui, anchor), None);
    ui.tree
        .node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::Flex))
        .unwrap();
    ui.tree.append_child(other, anchor).unwrap();
    assert_eq!(anchor_bounds(&ui, anchor), None);

    let menu = ui.tree.spawn(NodeKind::Box, NodeStyle::default());
    ui.tree.append_child(menu, anchor).unwrap();
    ui.tree
        .open_layer(root, Layer::new(menu, LayerKind::Menu))
        .unwrap();
    assert_eq!(anchor_bounds(&ui, anchor), Some(rect));
    ui.tree
        .node_mut(root)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default()
                    .with(|semantics| semantics.flags = SemanticsFlags::DISABLED),
            ))
        })
        .unwrap();
    assert_eq!(anchor_bounds(&ui, anchor), None);
}

#[test]
fn unavailable_global_origin_opens_an_anchored_owner_layer_without_a_window() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchor = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(64.0);
                style.height = Length::Px(28.0);
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    let fallback_root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(120.0);
            style.height = Length::Px(40.0);
        }),
    );
    let popup_focus = tree
        .spawn_child(
            fallback_root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.height = Length::Percent(100.0);
                style.focus_mode = FocusMode::All;
                style.autofocus = true;
            }),
        )
        .unwrap();
    let request = NativePopup {
        owner: HostWindowId::PRIMARY,
        surface: SurfaceId(4),
        anchor,
        placement: Placement {
            gap: 6.0,
            ..Placement::default()
        },
        working_area: None,
        fallback_root,
    };
    let mut state = (
        HostedSurface::new(tree, Default::default(), Default::default(), root),
        InTreePopups::default(),
    );
    let mut text = TextLayoutCache::new();
    let screen = UiSurface::ScreenOverlay {
        width: 320.0,
        height: 240.0,
        scale_factor: 1.0,
    };
    let mut window_creations = 0;
    let mut open = |state: &mut (HostedSurface, InTreePopups), origin| {
        present_popup(
            state,
            origin,
            |_, _| {
                window_creations += 1;
                Ok(())
            },
            |(ui, popups)| popups.open(ui, request),
        )
        .unwrap();
    };

    state
        .0
        .step(frame_input(root, screen, 0.0), &mut text, None)
        .unwrap();
    assert!(state.0.tree.set_focus_in(root, anchor));

    let escape = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
        repeat: false,
    };
    let outside = |phase: PointerPhase| phase.at(PointerId::Mouse, [300.0, 200.0]);
    for (index, dismiss) in [
        escape,
        outside(PointerPhase::Up(PointerButton::Primary)),
        InputEvent::WindowFocus(false),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = state
            .0
            .tree
            .dispatch(root, InputEvent::WindowFocus(true), Default::default());
        open(&mut state, None);
        let (ui, popups) = &mut state;
        ui.step(frame_input(root, screen, 0.0), &mut text, None)
            .unwrap();
        assert!(popups.contains(ui, request.surface));
        assert_eq!(ui.tree.layer_surface(fallback_root), Some(root));
        let anchor_bounds = ui.tree.visual_bounds(anchor).unwrap();
        let rect = ui.tree.visual_bounds(fallback_root).unwrap();
        assert_eq!(rect.x, anchor_bounds.x);
        assert_eq!(rect.y, anchor_bounds.y + anchor_bounds.height + 6.0);
        assert_eq!(
            ui.tree.hit_test(root, [rect.x + 1.0, rect.y + 1.0]),
            Some(popup_focus)
        );
        assert_eq!(ui.tree.focused(), Some(popup_focus));
        if index == 0 {
            ui.tree
                .node_mut(anchor)
                .unwrap()
                .edit_style(|style| style.height = Length::Px(36.0))
                .unwrap();
            ui.step(frame_input(root, screen, 0.0), &mut text, None)
                .unwrap();
            assert_eq!(
                ui.tree.visual_bounds(fallback_root).unwrap().y,
                rect.y + 8.0
            );
        }

        if matches!(dismiss, InputEvent::PointerUp { .. }) {
            let _ = ui.tree.dispatch(
                root,
                outside(PointerPhase::Down(PointerButton::Primary)),
                Default::default(),
            );
            assert!(popups.contains(ui, request.surface));
        }
        let _ = ui.tree.dispatch(root, dismiss, Default::default());
        assert!(!popups.contains(ui, request.surface));
        assert_eq!(ui.tree.layer_surface(fallback_root), None);
        assert_eq!(ui.tree.focused(), Some(anchor));
    }

    let _ = state
        .0
        .tree
        .dispatch(root, InputEvent::WindowFocus(true), Default::default());
    open(&mut state, None);
    assert!(state.1.close(&mut state.0, request.surface));
    assert_eq!(state.0.tree.focused(), Some(anchor));

    open(&mut state, None);
    assert!(state.1.close_all(Some(&mut state.0)));
    assert_eq!(state.0.tree.focused(), Some(anchor));

    struct InterceptBlur;
    impl HostApp for InterceptBlur {
        fn intercept_input(
            &mut self,
            _: SurfaceId,
            _: &mut HostedSurface,
            event: &InputEvent,
        ) -> bool {
            matches!(event, InputEvent::WindowFocus(false))
        }
    }

    open(&mut state, None);
    let (ui, popups) = &mut state;
    ui.step(frame_input(root, screen, 0.0), &mut text, None)
        .unwrap();
    let blur = InputEvent::WindowFocus(false);
    let intercepted = InterceptBlur.intercept_input(SurfaceId::ROOT, ui, &blur);
    if !intercepted {
        let _ = ui.tree.dispatch(root, blur, Default::default());
    }
    assert!(intercepted && ui.tree.window_has_focus(root));
    assert!(popups.contains(ui, request.surface));
    assert!(!popups.sync_owner(Some(ui), true, None));
    assert!(!popups.sync_owner(Some(ui), true, Some(true)));
    assert!(popups.sync_owner(Some(ui), true, Some(false)));
    assert!(!popups.contains(ui, request.surface));
    assert_eq!(ui.tree.layer_surface(fallback_root), None);
    assert_eq!(ui.tree.focused(), Some(anchor));
    assert_eq!(window_creations, 0);
}

#[test]
fn dropped_popup_first_frame_does_not_admit_a_window_or_reserve_its_surface() {
    let mut dock = Dockspace::default();
    let surface = SurfaceId(4);
    let first = HostWindowId(2);
    let retry = HostWindowId(3);
    let ticket = dock
        .begin_presentation_with_role(surface, first, DockPlacement::Tab, SurfaceRole::Utility)
        .unwrap();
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
    assert_eq!(
        dock.active_document_context(),
        Some(ActiveDocumentPane {
            window: retry,
            surface
        })
    );
}

#[test]
fn accepted_native_popup_frames_keep_the_document_context() {
    let mut dock = Dockspace::default();
    let owner = HostWindowId::PRIMARY;
    let document = SurfaceId::ROOT;
    let popup = SurfaceId(2);
    let window = HostWindowId(2);
    let context = Some(ActiveDocumentPane {
        window: owner,
        surface: document,
    });
    assert!(dock.register(document, owner));
    let ticket = dock
        .begin_presentation_with_role(popup, window, DockPlacement::Tab, SurfaceRole::Utility)
        .unwrap();
    assert_eq!(dock.active_document_context(), context);
    dock.acknowledge(ticket, PresentationReceipt::Presented(window))
        .unwrap();
    assert_eq!(dock.active_document_context(), context);
    assert!(dock.activate(window, popup));
    assert_eq!(dock.active_surface(window), Some(popup));
    assert_eq!(dock.active_document_context(), context);
}

#[test]
fn native_popup_family_survives_focus_entering_the_popup_until_focus_leaves() {
    let owner = HostWindowId::PRIMARY;
    let popup = HostWindowId(2);
    let submenu = HostWindowId(3);
    let other = HostWindowId(4);
    let other_popup = HostWindowId(5);
    let popups = [(popup, owner), (submenu, popup), (other_popup, other)];

    for focused in [owner, popup, submenu] {
        assert_eq!(
            popup_dismissals(&popups, Some(focused), |_| true),
            [other_popup]
        );
    }
    assert_eq!(
        popup_dismissals(&popups, Some(other), |_| true),
        [popup, submenu]
    );
    assert_eq!(
        popup_dismissals(&popups, None, |_| true),
        [popup, submenu, other_popup]
    );
}

#[test]
fn minimizing_the_owner_dismisses_even_its_focused_popup_descendants() {
    let owner = HostWindowId::PRIMARY;
    let popup = HostWindowId(2);
    let submenu = HostWindowId(3);
    assert_eq!(
        popup_dismissals(&[(popup, owner), (submenu, popup)], Some(submenu), |id| {
            id != owner
        }),
        [popup, submenu]
    );
}

#[test]
fn closing_a_popup_applies_its_surface_lifecycle() {
    struct App;
    impl HostApp for App {}

    let id = SurfaceId(4);
    let screen = UiSurface::ScreenOverlay {
        width: 90.0,
        height: 60.0,
        scale_factor: 1.0,
    };
    for (lifecycle, retained_paint) in [
        (KeepLifecycle::Keep, Some(true)),
        (KeepLifecycle::Release, Some(false)),
        (KeepLifecycle::Destroy, None),
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
                style.width = Length::Px(40.0);
                style.height = Length::Px(20.0);
                style.background = Color::from_srgb8(40, 82, 100, 255);
            }),
        );
        tree.set_focus(Some(root));
        let tree_id = tree.id();
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut text = TextLayoutCache::new();
        ui.step(frame_input(root, screen, 0.0), &mut text, None)
            .unwrap();
        let paint = ui.draw_list().commands().to_vec();
        assert!(!paint.is_empty());
        let mut surfaces = [(id, (ui, lifecycle))].into_iter().collect();

        let _ = suspend_surface(
            &mut App,
            &mut Default::default(),
            &mut surfaces,
            (crate::dock::HostWindowId::PRIMARY, id),
            &mut text,
        );

        let Some(retained_paint) = retained_paint else {
            assert!(!surfaces.contains_key(&id));
            continue;
        };
        let (ui, _) = &surfaces[&id];
        assert_eq!(ui.tree.id(), tree_id);
        assert_eq!(ui.tree.focused(), None);
        assert_eq!(ui.focused, Some(root));
        if retained_paint {
            assert_eq!(ui.draw_list().commands(), paint);
        } else {
            assert!(ui.draw_list().commands().is_empty());
        }

        // Closing a reopened popup before its first presentation keeps the remembered focus.
        let _ = suspend_surface(
            &mut App,
            &mut Default::default(),
            &mut surfaces,
            (crate::dock::HostWindowId::PRIMARY, id),
            &mut text,
        );
        assert_eq!(surfaces[&id].0.focused, Some(root));
    }
}
