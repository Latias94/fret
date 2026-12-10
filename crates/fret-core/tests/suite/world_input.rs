use fret_core::{
    ActionId, CursorIcon, EventKind, InputDeviceId, InputEvent, NodeId, NodeKind, NodeStyle,
    PhysicalSequenceId, PointerButton, PointerFilter, PointerId, PseudoState, Ray3, ScrollSample,
    ScrollSessionState, ScrollSourceId, UiAction, UiTree, WorldPointerRouter, WorldPointerTarget,
    WorldUiFace, WorldUiPanel, WorldUiQuad, input::PointerPhase,
};
use fret_render::{Rect, UiSurface};

const DOWN: PointerPhase = PointerPhase::Down(PointerButton::Primary);
const MOVE: PointerPhase = PointerPhase::Move([0.0; 2]);
const UP: PointerPhase = PointerPhase::Up(PointerButton::Primary);
const RAY: PointerId = PointerId::Ray(7);
const CLICK: ActionId = ActionId(1);
const RELEASE: ActionId = ActionId(2);

type Target = WorldPointerTarget<usize>;

#[test]
fn aspect_contained_hud_maps_points_and_routes_letterbox_to_the_scene() {
    use fret_core::layout::{LayoutPass, Length, RootSizing, ViewportMetrics};
    use fret_core::{UiScalePolicy, UiScaleSnap};

    let mapping = UiScalePolicy::ContainAspect {
        reference: [320.0, 180.0],
    }
    .resolve(
        [800.0, 600.0],
        1.0,
        1.0,
        UiScaleSnap::Continuous,
        Default::default(),
    );
    assert_eq!(mapping.logical_size(), [320.0, 180.0]);
    assert_eq!(
        mapping.physical_content_rect(),
        Rect::new(0.0, 75.0, 800.0, 450.0)
    );
    assert_eq!(mapping.hit_point([400.0, 300.0]), Some([160.0, 90.0]));
    assert_eq!(mapping.physical_point([160.0, 90.0]), [400.0, 300.0]);

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Percent(100.0);
            style.height = Length::Percent(100.0);
        }),
    );
    tree.set_event_actions(root, &[(EventKind::Click, CLICK)]);
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([0.0; 2]))
            .for_root(root, RootSizing::Surface)
            .with_mapping(mapping),
    );
    assert_eq!(tree.bounds(root), Some(Rect::new(0.0, 0.0, 320.0, 180.0)));
    let mut router = WorldPointerRouter::<usize>::new(PointerId::Mouse, 0);
    let mut game = Vec::new();
    let mut dispatch = |target, event| match target {
        Target::Hud => {
            tree.dispatch_mapped_surface_pointer(root, mapping, event, Default::default())
                .consumed
        }
        Target::Scene => {
            game.push(event);
            true
        }
        Target::Panel(_) => unreachable!(),
    };
    for (point, expected) in [
        ([400.0, 50.0], Target::Scene),
        ([400.0, 300.0], Target::Hud),
    ] {
        for phase in [DOWN, UP] {
            assert_eq!(
                router.route(phase, point, ray(0.0), None, &[], &mut dispatch),
                Some(expected)
            );
        }
    }
    assert_eq!(
        game,
        [
            DOWN.at(PointerId::Mouse, [400.0, 50.0]),
            UP.at(PointerId::Mouse, [400.0, 50.0]),
            InputEvent::PointerLeave {
                id: PointerId::Mouse
            }
        ]
    );
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { action: CLICK, .. }]
    ));
}

#[test]
fn early_world_and_keyed_scroll_returns_publish_their_verdict() {
    use fret_core::{InputOrigin, RoutingVerdict, ScrollPhase, SeatId, SurfaceMapping};

    let mut surface = Surface::new(PointerFilter::Pass);
    let (tree, root) = (&mut surface.tree, surface.root);
    let mapping = SurfaceMapping::new(
        [100.0, 80.0],
        Rect::new(0.0, 0.0, 100.0, 80.0),
        1.0,
        1.0,
        [0.0; 4],
    );
    for phase in [DOWN, UP] {
        let event = phase.at(PointerId::Touch(1), [10.0; 2]);
        let _ = tree.dispatch_surface_pointer(root, event, Default::default());
    }
    for mapped in [false, true] {
        let sample = DOWN
            .at(PointerId::Mouse, [10.0; 2])
            .with_origin(InputOrigin::TouchEmulated);
        let suppressed = if mapped {
            tree.dispatch_mapped_surface_pointer(root, mapping, sample, Default::default())
        } else {
            tree.dispatch_surface_pointer(root, sample, Default::default())
        };
        assert!(suppressed.suppressed);
        assert_eq!(suppressed.verdict, RoutingVerdict::CleanupOnly);
        assert_eq!(
            tree.last_routing_verdict_for(root, SeatId::PRIMARY),
            Some(suppressed.verdict)
        );
    }
    let letterbox = tree.dispatch_mapped_surface_pointer(
        root,
        mapping,
        DOWN.at(PointerId::Mouse, [102.0, 10.0]),
        Default::default(),
    );
    assert_eq!(letterbox.verdict, RoutingVerdict::PassToEngine);
    assert_eq!(
        tree.last_routing_verdict_for(root, SeatId::PRIMARY),
        Some(letterbox.verdict)
    );
    let orphan = tree.dispatch_scroll_sample(
        root,
        ScrollSample {
            phase: ScrollPhase::Moved,
            ..keyed_scroll_started(4, 10)
        },
    );
    assert!(orphan.consumed);
    assert_eq!(orphan.verdict, RoutingVerdict::CleanupOnly);
    assert_eq!(
        tree.last_routing_verdict_for(root, SeatId::PRIMARY),
        Some(orphan.verdict)
    );
}

#[test]
fn secondary_press_in_the_letterbox_cancels_the_captured_hud_gesture() {
    use fret_core::{UiScalePolicy, UiScaleSnap, input::PointerCapture};

    let mapping = UiScalePolicy::ContainAspect {
        reference: [320.0, 180.0],
    }
    .resolve(
        [800.0, 600.0],
        1.0,
        1.0,
        UiScaleSnap::Continuous,
        Default::default(),
    );
    let mut hud = Surface::new(PointerFilter::Pass);
    let pointer = PointerId::Mouse;
    let mut router = WorldPointerRouter::<usize>::new(pointer, 0);
    let inside = mapping.physical_point([50.0, 10.0]);
    let bar = [inside[0], 35.0];
    let mut scene = Vec::new();
    let mut points = Vec::new();
    let mut route = |hud: &mut Surface, phase, point| {
        router.route(
            phase,
            point,
            ray(0.0),
            None,
            &[],
            |target, event| match target {
                Target::Hud => {
                    let moved = matches!(event, InputEvent::PointerMove { .. });
                    let response = hud.tree.dispatch_mapped_surface_pointer(
                        hud.root,
                        mapping,
                        event,
                        Default::default(),
                    );
                    if moved {
                        points.push(response.target);
                    }
                    response.consumed
                }
                Target::Scene => {
                    scene.push(event);
                    true
                }
                Target::Panel(_) => unreachable!(),
            },
        )
    };
    assert_eq!(route(&mut hud, DOWN, inside), Some(Target::Hud));
    assert!(hud.tree.capture_pointer(PointerCapture {
        id: pointer,
        button: PointerButton::Primary,
        target: hud.root,
        pointer_lock: false,
        cancel_on_escape: true,
    }));
    assert_eq!(route(&mut hud, MOVE, bar), Some(Target::Hud));
    for phase in [
        PointerPhase::Down(PointerButton::Secondary),
        PointerPhase::Up(PointerButton::Secondary),
        UP,
    ] {
        assert_eq!(route(&mut hud, phase, bar), Some(Target::Hud));
        assert_eq!(hud.tree.pointer_capture(pointer), None);
    }
    assert_eq!(points, [Some(hud.root)]);
    assert!(scene.is_empty());
    assert!(hud.actions().is_empty());
}

fn surface(z: f32) -> UiSurface {
    UiSurface::WorldSpace3D {
        width: 100.0,
        height: 80.0,
        pixels_per_unit: 50.0,
        raster_scale: 2.0,
        model_matrix: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, z, 1.0],
        ],
    }
}

fn ray(x: f32) -> Ray3 {
    Ray3 {
        origin: [x, 0.0, 0.0],
        dir: [0.0, 0.0, -1.0],
    }
}

#[test]
fn affine_columns_match_rendered_logical_pixels_and_mirrored_winding() {
    let mut surface = surface(-4.0);
    let UiSurface::WorldSpace3D { model_matrix, .. } = &mut surface else {
        unreachable!()
    };
    // Model X is scaled, reflected and tilted; model Y is scaled and sheared.
    *model_matrix = [
        [-2.0, 0.0, 1.0, 0.0],
        [1.0, 3.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [5.0, 2.0, -4.0, 1.0],
    ];
    let quad = WorldUiQuad::from_surface(surface).unwrap();
    // Rendered pixel (75, 15) is model (0.5, 0.5, 0), then world (4.5, 3.5, -3.5).
    let ray = Ray3 {
        origin: [4.5, 3.5, 0.5],
        dir: [0.0, 0.0, -2.0],
    };
    let hit = quad.pick(ray, Some(WorldUiFace::Front)).unwrap();
    assert_eq!(
        (hit.x, hit.y, hit.distance, hit.front_facing),
        (75.0, 15.0, 2.0, false)
    );
    assert!(quad.pick(ray, Some(WorldUiFace::Back)).is_none());
    let outside = Ray3 {
        origin: [0.5, 3.5, 0.5],
        ..ray
    };
    assert!(quad.pick(outside, None).is_none());
    let projected = quad.project_capture(outside).unwrap();
    assert_eq!((projected.x, projected.y), (175.0, 15.0));
}

#[test]
fn invalid_panels_and_unprojectable_rays_do_not_acquire_points() {
    assert!(
        WorldUiQuad::from_surface(UiSurface::ScreenOverlay {
            width: 10.0,
            height: 10.0,
            scale_factor: 1.0
        })
        .is_none()
    );
    for column in [[0.0; 4], [f32::NAN, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 1.0]] {
        let mut invalid = surface(-2.0);
        if let UiSurface::WorldSpace3D { model_matrix, .. } = &mut invalid {
            model_matrix[0] = column;
        }
        assert!(WorldUiQuad::from_surface(invalid).is_none());
    }
    let quad = WorldUiQuad::from_surface(surface(-2.0)).unwrap();
    for dir in [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [f32::NAN; 3]] {
        assert!(quad.project_capture(Ray3 { dir, ..ray(0.0) }).is_none());
    }
}

struct Surface {
    tree: UiTree,
    root: NodeId,
}

impl Surface {
    fn new(events: PointerFilter) -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|s| s.pointer_filter = events),
        );
        tree.node_mut(root)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 100.0, 80.0))
            .unwrap();
        tree.set_event_actions(
            root,
            &[(EventKind::Click, CLICK), (EventKind::PointerUp, RELEASE)],
        );
        Self { tree, root }
    }

    fn receives(&mut self, events: PointerFilter) {
        self.tree
            .node_mut(self.root)
            .unwrap()
            .edit_style(|s| s.pointer_filter = events)
            .unwrap();
    }

    fn actions(&mut self) -> Vec<ActionId> {
        self.tree
            .drain_actions()
            .filter_map(|a| match a {
                UiAction::Trigger { action, .. } => Some(action),
                _ => None,
            })
            .collect()
    }
}

struct Scene {
    hud: Surface,
    panels: [Surface; 2],
    presented: [WorldUiPanel<usize>; 2],
    events: Vec<(Target, InputEvent)>,
}

impl Scene {
    fn new() -> Self {
        Self {
            hud: Surface::new(PointerFilter::IgnoreSelf),
            panels: std::array::from_fn(|_| Surface::new(PointerFilter::Pass)),
            // Deliberately present the far panel first.
            presented: [-4.0, -2.0].map(|z| WorldUiPanel {
                id: usize::from(z == -2.0),
                quad: WorldUiQuad::from_surface(surface(z)).unwrap(),
                cull: Some(WorldUiFace::Back),
            }),
            events: Vec::new(),
        }
    }

    fn dispatch(&mut self, target: Target, event: InputEvent) -> bool {
        self.events.push((target, event.clone()));
        let surface = match target {
            Target::Hud => &mut self.hud,
            Target::Panel(id) => &mut self.panels[id],
            Target::Scene => return false,
        };
        surface
            .tree
            .dispatch_surface_pointer(surface.root, event, Default::default())
            .consumed
    }

    fn route(
        &mut self,
        router: &mut WorldPointerRouter<usize>,
        phase: PointerPhase,
        ray: Ray3,
        occluder: Option<f32>,
    ) -> Option<Target> {
        let panels = self.presented;
        router.route(
            phase,
            [10.0 + ray.origin[0] * 6.0, 10.0],
            ray,
            occluder,
            &panels,
            |t, e| self.dispatch(t, e),
        )
    }
}

fn router() -> WorldPointerRouter<usize> {
    WorldPointerRouter::new(PointerId::Mouse, 7)
}

#[test]
fn fresh_press_uses_hud_then_nearest_eligible_panel_in_front_of_scene() {
    let mut scene = Scene::new();
    let mut router = router();
    for (hud, near, occluder, expected) in [
        (
            PointerFilter::Pass,
            PointerFilter::Pass,
            Some(1.0),
            Target::Hud,
        ),
        (
            PointerFilter::IgnoreSelf,
            PointerFilter::Pass,
            None,
            Target::Panel(1),
        ),
        (
            PointerFilter::IgnoreSelf,
            PointerFilter::IgnoreTree,
            None,
            Target::Panel(0),
        ),
        (
            PointerFilter::IgnoreSelf,
            PointerFilter::IgnoreTree,
            Some(3.0),
            Target::Scene,
        ),
        (
            PointerFilter::IgnoreSelf,
            PointerFilter::Pass,
            Some(2.0),
            Target::Scene,
        ),
    ] {
        scene.hud.receives(hud);
        scene.panels[1].receives(near);
        assert_eq!(
            scene.route(&mut router, DOWN, ray(0.0), occluder),
            Some(expected)
        );
        assert_eq!(
            scene.route(&mut router, UP, ray(0.0), occluder),
            Some(expected)
        );
        assert_eq!(router.owner(), None);
    }
}

#[test]
fn scene_down_drag_into_either_panel_delivers_zero_ui_clicks() {
    let mut scene = Scene::new();
    let mut router = router();
    assert_eq!(
        scene.route(&mut router, DOWN, ray(-0.75), Some(1.0)),
        Some(Target::Scene)
    );
    assert!(scene.events.iter().all(|(_, event)| !matches!(
        event,
        InputEvent::PointerCancel { .. } | InputEvent::PointerUp { .. }
    )));
    scene.events.clear();
    for phase in [MOVE, UP] {
        assert_eq!(
            scene.route(&mut router, phase, ray(0.5), None),
            Some(Target::Scene)
        );
    }
    assert!(scene.events.iter().all(|(t, _)| *t == Target::Scene));
    assert!(scene.panels.iter_mut().all(|p| p.actions().is_empty()));
    assert!(scene.hud.actions().is_empty());
}

#[test]
fn panel_drag_beyond_finite_quad_delivers_one_local_terminal_despite_occlusion() {
    let mut scene = Scene::new();
    let mut router = router();
    let panel = Target::Panel(1);
    assert_eq!(scene.route(&mut router, DOWN, ray(0.0), None), Some(panel));
    assert!(scene.panels[1].tree.pointer_capture(RAY).is_some());
    scene.hud.receives(PointerFilter::Pass);
    scene.events.clear();
    for phase in [MOVE, UP] {
        assert_eq!(
            scene.route(&mut router, phase, ray(2.0), Some(0.5)),
            Some(panel)
        );
    }
    assert_eq!(scene.route(&mut router, UP, ray(0.0), None), None);
    assert_eq!(
        scene.events,
        vec![
            (
                panel,
                PointerPhase::Move([100.0, 0.0]).at(RAY, [150.0, 40.0])
            ),
            (panel, UP.at(RAY, [150.0, 40.0])),
        ]
    );
    assert_eq!(scene.panels[1].actions(), [RELEASE]);
    assert!(scene.panels[1].tree.pointer_capture(RAY).is_none());
}

#[test]
fn parallel_ray_capture_loss_blur_and_retired_surface_cancel_once() {
    let panel = Target::Panel(1);
    let mut scene = Scene::new();
    let mut router = router();
    for cause in [
        "parallel",
        "lostpointercapture",
        "blur",
        "surface removed",
        "missing panel",
    ] {
        assert_eq!(scene.route(&mut router, DOWN, ray(0.0), None), Some(panel));
        scene.events.clear();
        router.remove_surface(Target::Panel(0), |t, e| scene.dispatch(t, e));
        match cause {
            "parallel" => {
                assert_eq!(
                    scene.route(
                        &mut router,
                        MOVE,
                        Ray3 {
                            dir: [1.0, 0.0, 0.0],
                            ..ray(0.0)
                        },
                        None
                    ),
                    None
                );
            }
            "surface removed" => {
                router.remove_surface(panel, |t, e| scene.dispatch(t, e));
                assert_eq!(
                    scene.events,
                    [(panel, InputEvent::PointerCancel { id: RAY })]
                );
                assert_eq!(router.owner(), None);
                let retiring = &mut scene.panels[1];
                assert!(retiring.tree.pointer_capture(RAY).is_none());
                assert!(retiring.tree.remove_subtree(retiring.root));
                scene.panels[1] = Surface::new(PointerFilter::Pass);
            }
            "missing panel" => {
                assert_eq!(
                    router.route(MOVE, [10.0; 2], ray(0.0), None, &[], |t, e| scene
                        .dispatch(t, e)),
                    None
                );
            }
            "blur" => {
                router.cancel(|t, e| scene.dispatch(t, e));
                let surface = &mut scene.panels[1];
                for focused in [false, true] {
                    let _ = surface.tree.dispatch(
                        surface.root,
                        InputEvent::WindowFocus(focused),
                        Default::default(),
                    );
                }
            }
            _ => router.cancel(|t, e| scene.dispatch(t, e)),
        }
        router.cancel(|t, e| scene.dispatch(t, e));
        assert_eq!(scene.route(&mut router, UP, ray(0.0), None), None);
        assert_eq!(
            scene.events,
            [(panel, InputEvent::PointerCancel { id: RAY })],
            "{cause}"
        );
        assert_eq!(router.owner(), None);
        assert!(scene.panels[1].tree.pointer_capture(RAY).is_none());
        assert!(scene.panels[1].actions().is_empty());
    }
    assert_eq!(scene.route(&mut router, DOWN, ray(0.0), None), Some(panel));
    assert_eq!(scene.route(&mut router, UP, ray(0.0), None), Some(panel));
    assert_eq!(scene.panels[1].actions(), [RELEASE, CLICK]);
}

#[test]
fn unclaimed_chord_button_releases_only_on_its_press_recipient() {
    let panel = Target::Panel(1);
    let secondary_down = PointerPhase::Down(PointerButton::Middle);
    let secondary_up = PointerPhase::Up(PointerButton::Middle);
    for [first, second] in [[UP, secondary_up], [secondary_up, UP]] {
        let mut scene = Scene::new();
        let mut router = router();
        assert_eq!(scene.route(&mut router, DOWN, ray(0.0), None), Some(panel));
        assert_eq!(
            scene.route(&mut router, secondary_down, ray(0.0), None),
            Some(Target::Scene)
        );
        assert_eq!(router.owner(), Some(panel));
        scene.events.clear();
        for phase in [first, second] {
            let target = if matches!(phase, PointerPhase::Up(PointerButton::Primary)) {
                panel
            } else {
                Target::Scene
            };
            assert_eq!(
                scene.route(&mut router, phase, ray(0.0), None),
                Some(target)
            );
        }
        let releases = scene
            .events
            .iter()
            .filter_map(|(target, event)| match event {
                InputEvent::PointerUp { button, .. } => Some((*target, *button)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(releases.len(), 2);
        assert!(releases.contains(&(panel, PointerButton::Primary)));
        assert!(releases.contains(&(Target::Scene, PointerButton::Middle)));
        assert_eq!(router.owner(), None);
        assert_eq!(scene.panels[1].actions(), [RELEASE, CLICK]);
    }

    let mut scene = Scene::new();
    let mut router = router();
    scene.route(&mut router, DOWN, ray(0.0), None);
    scene.route(&mut router, secondary_down, ray(0.0), None);
    scene.events.clear();
    router.cancel(|target, event| scene.dispatch(target, event));
    assert_eq!(
        scene.events,
        [
            (panel, InputEvent::PointerCancel { id: RAY }),
            (
                Target::Scene,
                InputEvent::PointerCancel {
                    id: PointerId::Mouse
                }
            ),
        ]
    );
    assert_eq!(scene.route(&mut router, secondary_up, ray(0.0), None), None);
    assert_eq!(scene.route(&mut router, UP, ray(0.0), None), None);
}

#[test]
fn passive_hud_secondary_middle_and_wheel_pass_through() {
    let mut scene = Scene::new();
    scene.hud.receives(PointerFilter::Pass);
    scene.hud.tree.set_event_actions(scene.hud.root, &[]);
    let mut router = router();
    for button in [PointerButton::Secondary, PointerButton::Middle] {
        for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
            assert_eq!(
                scene.route(&mut router, phase, ray(2.0), None),
                Some(Target::Scene)
            );
        }
    }
    let wheel = PointerPhase::Wheel([0.0, 10.0], Default::default());
    assert_eq!(
        scene.route(&mut router, wheel, ray(2.0), None),
        Some(Target::Scene)
    );
    assert_eq!(
        scene.route(&mut router, DOWN, ray(2.0), None),
        Some(Target::Hud)
    );
    assert_eq!(
        scene.route(&mut router, wheel, ray(2.0), None),
        Some(Target::Scene)
    );
    assert_eq!(
        scene.route(&mut router, UP, ray(2.0), None),
        Some(Target::Hud)
    );
    assert!(scene.hud.actions().is_empty());
}

#[test]
fn modal_blocks_independent_scroll_during_a_scene_press_without_stealing_release() {
    use fret_core::{
        ScrollPhase,
        behaviors::{Layer, LayerKind},
    };

    let mut scene = Scene::new();
    let mut router = router();
    let ray = ray(2.0);
    assert_eq!(
        scene.route(&mut router, DOWN, ray, Some(1.0)),
        Some(Target::Scene)
    );
    let root = scene.hud.root;
    let tree = &mut scene.hud.tree;
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(modal)
        .unwrap()
        .set_bounds(Rect::new(40.0, 40.0, 70.0, 60.0))
        .unwrap();
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| layer.dismiss_on_backdrop = true),
    )
    .unwrap();
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(popup)
        .unwrap()
        .set_bounds(Rect::new(12.0, 5.0, 24.0, 18.0))
        .unwrap();
    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();

    scene.events.clear();
    for scroll in [
        PointerPhase::Wheel([0.0, 30.0], Default::default()),
        PointerPhase::TrackpadScroll([0.0, 12.0], Default::default(), ScrollPhase::Moved),
    ] {
        assert_eq!(
            scene.route(&mut router, scroll, ray, Some(1.0)),
            Some(Target::Hud)
        );
        assert_eq!(router.owner(), Some(Target::Scene));
    }
    assert!(
        scene
            .events
            .iter()
            .all(|(target, _)| *target == Target::Hud)
    );
    assert!(scene.hud.tree.drain_dismiss_attempts().next().is_none());
    for phase in [MOVE, UP] {
        assert_eq!(
            scene.route(&mut router, phase, ray, Some(1.0)),
            Some(Target::Scene)
        );
    }
    assert!(matches!(
        &scene.events[scene.events.len() - 2..],
        [
            (Target::Scene, InputEvent::PointerMove { .. }),
            (Target::Scene, InputEvent::PointerUp { .. }),
        ]
    ));
    assert_eq!(router.owner(), None);
}

#[test]
fn explicit_scroll_releases_the_panel_after_the_ray_leaves_it() {
    use fret_core::ScrollPhase;
    use fret_core::layout::{LayoutPass, Length, Overflow, RootSizing, ViewportMetrics};

    let mut scene = Scene::new();
    let panel = &mut scene.panels[1];
    panel
        .tree
        .node_mut(panel.root)
        .unwrap()
        .edit_style(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(80.0);
            style.overflow_y = Overflow::Scroll;
        })
        .unwrap();
    let content = panel
        .tree
        .spawn_child(
            panel.root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(180.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    panel.tree.layout(
        LayoutPass::new(ViewportMetrics::new([100.0, 80.0]))
            .for_root(panel.root, RootSizing::Surface),
    );
    assert_eq!(panel.tree.scroll_limit(panel.root)[1], 100.0);
    let scroll =
        |delta, phase| PointerPhase::TrackpadScroll([0.0, delta], Default::default(), phase);
    let mut router = router();
    scene.route(
        &mut router,
        scroll(0.0, ScrollPhase::Started),
        ray(0.0),
        None,
    );
    assert_eq!(
        scene.route(
            &mut router,
            scroll(130.0, ScrollPhase::Moved),
            ray(0.0),
            None
        ),
        Some(Target::Panel(1))
    );
    let panel = &mut scene.panels[1];
    assert_eq!(panel.tree.scroll_offset(panel.root)[1], 100.0);
    let held = panel.tree.visual_bounds(content).unwrap().y;
    assert!(held < -100.0);
    let _ = panel.tree.tick_animations(0.5);
    assert_eq!(panel.tree.visual_bounds(content).unwrap().y, held);

    assert_eq!(
        scene.route(&mut router, scroll(0.0, ScrollPhase::Ended), ray(2.0), None),
        Some(Target::Scene)
    );
    assert!(
        scene
            .events
            .iter()
            .any(|(target, event)| *target == Target::Panel(1)
                && matches!(
                    event,
                    InputEvent::TrackpadScroll {
                        phase: ScrollPhase::Ended,
                        delta: [0.0, 0.0],
                        ..
                    }
                ))
    );
    let panel = &mut scene.panels[1];
    let _ = panel.tree.tick_animations(1.0);
    assert_eq!(panel.tree.visual_bounds(content).unwrap().y, -100.0);
    assert!(panel.actions().is_empty());
    assert_eq!(router.owner(), None);
}

#[test]
fn an_unprojectable_scroll_cancels_both_the_panel_press_and_its_scroll() {
    use fret_core::ScrollPhase;

    let mut scene = Scene::new();
    let mut router = router();
    let panel = Target::Panel(1);
    assert_eq!(scene.route(&mut router, DOWN, ray(0.0), None), Some(panel));
    scene.route(
        &mut router,
        PointerPhase::TrackpadScroll([0.0; 2], Default::default(), ScrollPhase::Started),
        ray(0.0),
        None,
    );
    scene.events.clear();

    assert_eq!(
        scene.route(
            &mut router,
            PointerPhase::TrackpadScroll([0.0, 10.0], Default::default(), ScrollPhase::Moved),
            Ray3 {
                dir: [1.0, 0.0, 0.0],
                ..ray(0.0)
            },
            None,
        ),
        None
    );
    assert_eq!(router.owner(), None);
    assert!(matches!(
        scene.events.as_slice(),
        [
            (press_target, InputEvent::PointerCancel { id: RAY }),
            (scroll_target, InputEvent::TrackpadScroll {
                id: RAY, phase: ScrollPhase::Cancelled, delta: [0.0, 0.0], ..
            })
        ] if *press_target == panel && *scroll_target == panel
    ));
    scene.events.clear();
    router.cancel(|target, event| scene.dispatch(target, event));
    assert!(scene.events.is_empty());
}

fn keyed_scroll_started(device: u64, time_ns: u64) -> ScrollSample {
    ScrollSample {
        source: ScrollSourceId {
            device: InputDeviceId(device),
            pointer: PointerId::Mouse,
            sequence: PhysicalSequenceId(1),
        },
        phase: fret_core::ScrollPhase::Started,
        delta: [0.0; 2],
        point: [12.0, 16.0],
        time_ns,
    }
}

#[test]
fn world_surface_removal_cancels_both_scroll_kinds_only_on_that_surface() {
    use fret_core::ScrollPhase;

    let mut scene = Scene::new();
    let mut router = router();
    let hud = Target::Hud;
    let panel = Target::Panel(1);
    let panels = [scene.presented[1]];
    let started = keyed_scroll_started(5, 10);
    let moved = ScrollSample {
        phase: ScrollPhase::Moved,
        point: [14.0, 19.0],
        time_ns: 20,
        ..started
    };
    let independent = keyed_scroll_started(6, 30);
    let legacy_started =
        PointerPhase::TrackpadScroll([0.0; 2], Default::default(), ScrollPhase::Started);
    assert_eq!(
        router.route(
            legacy_started,
            [10.0; 2],
            ray(0.0),
            None,
            &panels,
            |target, event| {
                let _ = scene.dispatch(target, event);
                target == panel
            }
        ),
        Some(panel)
    );
    for (sample, ray, claim) in [
        (started, ray(0.0), panel),
        (moved, ray(0.25), panel),
        (independent, ray(0.0), hud),
    ] {
        assert_eq!(
            router.route_scroll_sample(
                sample,
                Default::default(),
                ray,
                None,
                &panels,
                |target, _, sample| {
                    let surface = match target {
                        Target::Hud => &mut scene.hud,
                        Target::Panel(index) => &mut scene.panels[index],
                        Target::Scene => unreachable!(),
                    };
                    let _ = surface
                        .tree
                        .dispatch_scroll_sample(surface.root, sample.unwrap());
                    target == claim
                }
            ),
            Some(claim)
        );
    }

    let legacy_cancel =
        PointerPhase::TrackpadScroll([0.0; 2], Default::default(), ScrollPhase::Cancelled);
    let keyed_cancel = |id, sample: ScrollSample| InputEvent::KeyedScrollCancel {
        id,
        sample: ScrollSample {
            phase: ScrollPhase::Cancelled,
            ..sample
        },
    };
    scene.events.clear();
    router.remove_surface(panel, |target, event| scene.dispatch(target, event));
    assert_eq!(
        scene.events,
        [
            (panel, legacy_cancel.at(RAY, [50.0, 40.0])),
            (
                panel,
                keyed_cancel(
                    RAY,
                    ScrollSample {
                        point: [62.5, 40.0],
                        ..moved
                    }
                ),
            ),
        ]
    );
    let removed = &scene.panels[1];
    assert_eq!(
        removed
            .tree
            .scroll_session_state(removed.root, started.source),
        None
    );
    for source in [started.source, independent.source] {
        assert_eq!(
            scene.hud.tree.scroll_session_state(scene.hud.root, source),
            Some(ScrollSessionState::Direct)
        );
    }

    scene.events.clear();
    router.cancel(|target, event| scene.dispatch(target, event));
    assert_eq!(scene.events.len(), 3);
    assert!(
        scene
            .events
            .contains(&(hud, legacy_cancel.at(PointerId::Mouse, [10.0; 2])))
    );
    let surface = &scene.hud;
    for sample in [moved, independent] {
        assert!(
            scene
                .events
                .contains(&(hud, keyed_cancel(PointerId::Mouse, sample)))
        );
        assert_eq!(
            surface
                .tree
                .scroll_session_state(surface.root, sample.source),
            None
        );
    }
    scene.events.clear();
    router.cancel(|target, event| scene.dispatch(target, event));
    assert!(scene.events.is_empty());
}

#[test]
fn unprojectable_keyed_scroll_preserves_other_sources_and_the_panel_press() {
    use fret_core::ScrollPhase;

    let mut scene = Scene::new();
    let mut router = router();
    let panel = Target::Panel(1);
    let panels = [scene.presented[1]];
    assert_eq!(scene.route(&mut router, DOWN, ray(0.0), None), Some(panel));
    let legacy = PointerPhase::TrackpadScroll([0.0; 2], Default::default(), ScrollPhase::Started);
    let _ = scene.route(&mut router, legacy, ray(0.0), None);
    let other = keyed_scroll_started(3, 10);
    let current = keyed_scroll_started(9, 20);
    let [_, current_point] = [other, current].map(|sample| {
        let mut point = None;
        assert_eq!(
            router.route_scroll_sample(
                sample,
                Default::default(),
                ray(0.0),
                None,
                &panels,
                |_, _, sample| {
                    point = sample.map(|sample| sample.point);
                    true
                }
            ),
            Some(panel)
        );
        point.unwrap()
    });

    let mut reports = Vec::new();
    assert_eq!(
        router.route_scroll_sample(
            ScrollSample {
                phase: ScrollPhase::Moved,
                time_ns: 30,
                ..current
            },
            Default::default(),
            Ray3 {
                dir: [1.0, 0.0, 0.0],
                ..ray(0.0)
            },
            None,
            &panels,
            |target, event, sample| {
                assert_eq!(target, panel);
                reports.push((event, sample));
                true
            }
        ),
        None
    );
    assert!(matches!(
        reports.as_slice(),
        [(InputEvent::KeyedScrollCancel { id: RAY, sample: keyed }, Some(current_report))]
        if keyed == current_report
            && current_report.source == current.source
            && current_report.phase == ScrollPhase::Cancelled
            && current_report.point == current_point
            && current_report.time_ns == 30
    ));
    assert_eq!(router.owner(), Some(panel));
    let moved = ScrollSample {
        phase: ScrollPhase::Moved,
        time_ns: 40,
        ..other
    };
    assert_eq!(
        router.route_scroll_sample(
            moved,
            Default::default(),
            ray(0.0),
            None,
            &panels,
            |target, _, sample| {
                assert_eq!(target, panel);
                assert_eq!(sample.unwrap().source, other.source);
                true
            }
        ),
        Some(panel)
    );
    assert_eq!(scene.route(&mut router, UP, ray(0.0), None), Some(panel));
    let mut cancellations = Vec::new();
    router.cancel(|_, event| {
        cancellations.push(event);
        true
    });
    assert!(
        matches!(cancellations.as_slice(), [
        InputEvent::TrackpadScroll { phase: ScrollPhase::Cancelled, .. },
        InputEvent::KeyedScrollCancel { id: RAY, sample },
        InputEvent::PointerLeave { id: RAY },
    ] if sample.source == other.source),
        "{cancellations:?}"
    );
}

#[test]
fn passive_hud_retains_hover_and_cursor_through_scene_buttons_and_wheel() {
    let mut scene = Scene::new();
    scene.hud.receives(PointerFilter::Pass);
    scene
        .hud
        .tree
        .node_mut(scene.hud.root)
        .unwrap()
        .set_cursor(Some(CursorIcon::Pointer))
        .unwrap();
    let mut router = router();
    let ray = ray(0.0);
    assert_eq!(scene.route(&mut router, MOVE, ray, None), Some(Target::Hud));

    let wheel = PointerPhase::Wheel([0.0, 10.0], Default::default());
    for phase in [
        wheel,
        PointerPhase::Down(PointerButton::Secondary),
        wheel,
        PointerPhase::Up(PointerButton::Secondary),
        PointerPhase::Down(PointerButton::Middle),
        PointerPhase::Up(PointerButton::Middle),
    ] {
        scene.events.clear();
        assert_eq!(
            scene.route(&mut router, phase, ray, None),
            Some(Target::Scene)
        );
        assert!(
            scene
                .hud
                .tree
                .pseudo_state(scene.hud.root)
                .contains(PseudoState::HOVERED)
        );
        assert_eq!(
            scene.hud.tree.cursor_icon(PointerId::Mouse),
            CursorIcon::Pointer
        );
        for panel in &scene.panels {
            assert!(
                !panel
                    .tree
                    .pseudo_state(panel.root)
                    .contains(PseudoState::HOVERED)
            );
            assert_eq!(panel.tree.cursor_icon(RAY), CursorIcon::Default);
        }
        assert!(
            scene
                .events
                .iter()
                .all(|(_, event)| !matches!(event, InputEvent::PointerLeave { .. }))
        );
    }

    scene.hud.receives(PointerFilter::IgnoreSelf);
    scene.events.clear();
    assert_eq!(
        scene.route(&mut router, MOVE, ray, None),
        Some(Target::Panel(1))
    );
    assert_eq!(
        scene.route(&mut router, MOVE, ray, None),
        Some(Target::Panel(1))
    );
    let leaves: Vec<_> = scene
        .events
        .iter()
        .filter(|(_, event)| matches!(event, InputEvent::PointerLeave { .. }))
        .cloned()
        .collect();
    assert_eq!(
        leaves,
        [(
            Target::Hud,
            InputEvent::PointerLeave {
                id: PointerId::Mouse
            }
        )]
    );
}

#[test]
fn scene_drag_starts_with_the_full_delta_after_a_passive_hud_press() {
    let mut scene = Scene::new();
    scene.hud.receives(PointerFilter::Pass);
    let mut router = router();
    assert_eq!(
        scene.route(&mut router, MOVE, ray(0.0), None),
        Some(Target::Hud)
    );
    assert_eq!(
        scene.route(
            &mut router,
            PointerPhase::Down(PointerButton::Middle),
            ray(0.0),
            None
        ),
        Some(Target::Scene)
    );
    scene.events.clear();
    assert_eq!(
        scene.route(&mut router, MOVE, ray(0.5), None),
        Some(Target::Scene)
    );
    assert_eq!(
        scene.events,
        [
            (
                Target::Scene,
                PointerPhase::Move([3.0, 0.0]).at(PointerId::Mouse, [13.0, 10.0])
            ),
            (
                Target::Hud,
                InputEvent::PointerLeave {
                    id: PointerId::Mouse
                }
            ),
        ]
    );
    assert!(
        !scene
            .hud
            .tree
            .pseudo_state(scene.hud.root)
            .contains(PseudoState::HOVERED)
    );
    assert_eq!(
        scene.route(
            &mut router,
            PointerPhase::Up(PointerButton::Middle),
            ray(0.5),
            None
        ),
        Some(Target::Scene)
    );
    assert_eq!(router.owner(), None);
}

#[test]
fn a_rejected_move_leaves_no_stationary_hover_on_the_candidate() {
    let mut scene = Scene::new();
    let mut router = router();
    assert_eq!(
        scene.route(&mut router, MOVE, ray(0.0), None),
        Some(Target::Panel(1))
    );
    scene.hud.receives(PointerFilter::Pass);
    scene.hud.tree.reconcile_pointer_hover(scene.hud.root);
    assert!(
        !scene
            .hud
            .tree
            .pseudo_state(scene.hud.root)
            .contains(PseudoState::HOVERED)
    );
    assert!(
        scene.panels[1]
            .tree
            .pseudo_state(scene.panels[1].root)
            .contains(PseudoState::HOVERED)
    );
}

#[test]
fn passive_hud_exit_clears_hover_without_cancelling_the_scene_press() {
    let button = PointerButton::Middle;
    for retiring in [true, false] {
        let mut scene = Scene::new();
        scene.hud.receives(PointerFilter::Pass);
        let mut router = router();
        assert_eq!(
            scene.route(&mut router, MOVE, ray(0.0), None),
            Some(Target::Hud)
        );
        assert_eq!(
            scene.route(&mut router, PointerPhase::Down(button), ray(0.0), None),
            Some(Target::Scene)
        );
        scene.events.clear();
        if retiring {
            router.remove_surface(Target::Hud, |t, e| scene.dispatch(t, e));
        } else {
            router.leave(|t, e| scene.dispatch(t, e));
        }
        assert_eq!(
            scene.events,
            [(
                Target::Hud,
                InputEvent::PointerLeave {
                    id: PointerId::Mouse
                }
            )]
        );
        assert!(
            !scene
                .hud
                .tree
                .pseudo_state(scene.hud.root)
                .contains(PseudoState::HOVERED)
        );
        assert_eq!(router.owner(), Some(Target::Scene));
        assert_eq!(
            scene.route(&mut router, PointerPhase::Up(button), ray(2.0), None),
            Some(Target::Scene)
        );
        assert_eq!(router.owner(), None);
    }
}
