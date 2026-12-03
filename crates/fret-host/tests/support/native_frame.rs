use fret_core::layout::{Length, ViewportMetrics};
use fret_core::paint::{PaintOverlay, PaintOverlayContext};
use fret_core::text::TextLayoutCache;
use fret_core::{
    CursorIcon, CursorResolver, InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PointerId,
    UiTree,
};
use fret_data::{frame::SurfaceFrameInput, patch::MountedBlueprint};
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

struct MountedApp(MountedBlueprint);

impl HostApp for MountedApp {
    fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        std::iter::once(&mut self.0)
    }
}

fn mount_controls(source: &str) -> (HostedSurface, MountedApp, SurfaceFrameInput) {
    let mut tree = UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut controls = fret_base::BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            fret_data::parse_blueprint(source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([120.0, 80.0]), 1.0, 0.0);
    (
        HostedSurface::new(tree, store, controls, root),
        MountedApp(mount),
        input,
    )
}

fn tree_view_fixture() -> (
    HostedSurface,
    MountedApp,
    SurfaceFrameInput,
    fret_base::ControlId,
) {
    let (mut ui, app, input) = mount_controls(
        r#"
        template Main {
            tree_view id=outline row-height=20 on-rename=rename {
                scroll_view id=rows scroll-axis=vertical width=120 height=60 {
                    host_slot id=content part=content width=120 flex-direction=column
                }
            }
        }
        template Row {
            state row_key ""
            state label ""
            box part=item width=120 height=20 {
                text_input id=rename part=input width=100 height=20
            }
        }
        "#,
    );
    let outline = ui.tree.find_by_key(ui.root, "outline").unwrap();
    let control = ui.controls.control(outline).unwrap();
    ui.controls
        .set_tree_view_skin(
            &mut ui.tree,
            &mut ui.store,
            &app.0,
            control,
            fret_base::TreeViewSkin::new(app.0.module().clone(), "Row", 8),
        )
        .unwrap();
    ui.controls
        .set_tree_view_rows(
            &mut ui.tree,
            &mut ui.store,
            control,
            (0..100).map(|i| fret_base::TreeRow::new(format!("row-{i}"), format!("Row {i}"))),
        )
        .unwrap();
    (ui, app, input, control)
}

#[test]
fn pointer_input_reconciles_virtual_rows_after_programmatic_scroll() {
    use crate::session::input::surface_input;
    use fret_core::PointerButton;

    let (mut ui, mut app, input, control) = tree_view_fixture();
    let mut text = TextLayoutCache::new();
    ui.step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    let viewport = ui.tree.find_by_key(ui.root, "rows").unwrap();
    assert!(
        ui.controls
            .tree_view(control)
            .unwrap()
            .row_node("row-40")
            .is_none()
    );
    assert!(ui.tree.set_scroll_offset(viewport, [0.0, 800.0]));
    let bounds = ui.tree.bounds(viewport).unwrap();
    let press = InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: [bounds.x + 50.0, bounds.y + 10.0],
    };
    ui.prepare_input_layout(SURFACE, &press, input, &mut text, &mut app)
        .unwrap();
    let row = ui
        .controls
        .tree_view(control)
        .unwrap()
        .row_node("row-40")
        .unwrap();
    assert_eq!(surface_input(&mut ui, &press, |_| None).target, Some(row));
}

#[test]
fn transferring_a_surface_preserves_the_tree_view_rename_draft() {
    use crate::session::input::surface_input;
    use fret_core::{KeyCode, KeyStroke, PointerButton, SeatId, UiAction, input::PointerCapture};

    let (mut ui, mut app, input, control) = tree_view_fixture();
    let mut text = TextLayoutCache::new();
    ui.step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(ui.controls.rename_tree_row(
        &mut ui.tree,
        &mut ui.store,
        ui.root,
        control,
        "row-0",
        SeatId::PRIMARY
    ));
    let editor = ui.tree.focused().unwrap();
    surface_input(&mut ui, &InputEvent::TextCommit("Renamed".into()), |_| None);
    assert_eq!(
        ui.tree.text_edit(editor).map(|edit| edit.draft()),
        Some("Renamed")
    );
    assert!(ui.tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: editor,
        pointer_lock: false,
        cancel_on_escape: true,
    }));

    ui.suspend_for_transfer();
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.text_edit(editor).map(|edit| edit.draft()),
        Some("Renamed")
    );
    surface_input(&mut ui, &InputEvent::WindowFocus(true), |_| None);
    let confirm = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    };
    assert!(surface_input(&mut ui, &confirm, |_| None).consumed);
    assert!(ui.tree.drain_actions().any(|action| matches!(action,
        UiAction::Trigger { action, payload: Some(payload), .. }
            if ui.store.action_interner().resolve(action) == Some("rename")
                && payload.as_object().and_then(|fields| fields.get("label")).and_then(|value| value.as_str()) == Some("Renamed")
    )));
}

#[test]
fn on_demand_redraw_keeps_toast_timers_running_until_expiration() {
    let (mut ui, mut app, mut input) = mount_controls(
        r#"
        template Main {
            toast_viewport id=toasts {
                box part=item width=100 height=20 { text "" part=message; }
            }
        }
        "#,
    );
    let mut text = TextLayoutCache::new();
    let viewport = ui.tree.find_by_key(ui.root, "toasts").unwrap();
    let viewport = ui.controls.control(viewport).unwrap();
    let toast = fret_base::Toast::new("Saved", Some(std::time::Duration::from_millis(120)));
    assert!(
        ui.controls
            .push_toast(&mut ui.tree, viewport, toast)
            .is_some()
    );
    input.delta_seconds = 0.05;
    for _ in 0..2 {
        let _ = ui.tree.take_anim_frame_request();
        let result = ui
            .step_with_app(SURFACE, input, &mut text, &mut app)
            .unwrap();
        assert!(result.motion_busy);
        assert!(!ui.tree.has_active_animations());
        assert!(!ui.tree.take_anim_frame_request());
        assert!(!ui.store.has_pending_layout_feedback(&ui.tree, ui.root));
        assert!(redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
    }
    let result = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(!result.motion_busy);
    assert_eq!(ui.controls.toast_presentations(viewport).count(), 0);
    assert!(!redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
}

#[cfg(feature = "backend-cpu")]
#[test]
fn cpu_damage_uses_only_the_current_retained_frame() {
    use fret_render::Color;

    struct App;
    impl HostApp for App {}

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let tile = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(20.0);
                style.height = Length::Px(16.0);
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([800.0, 600.0]), 1.0, 0.0);
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    ui.paint_cache.enable_damage_tracking();
    let step = |ui: &mut HostedSurface, text: &mut TextLayoutCache| {
        ui.step_with_app(SURFACE, input, text, &mut App).unwrap()
    };

    let first = step(&mut ui, &mut text);
    assert!(super::cpu_frame_damage(&ui, first, false).is_full());
    let idle = step(&mut ui, &mut text);
    assert!(!idle.repainted);
    assert!(super::cpu_frame_damage(&ui, idle, false).is_empty());
    assert!(super::cpu_frame_damage(&ui, idle, true).is_full());

    ui.tree
        .node_mut(tile)
        .unwrap()
        .set_background(Color::BLACK)
        .unwrap();
    let changed = step(&mut ui, &mut text);
    let damage = super::cpu_frame_damage(&ui, changed, false);
    assert!(!damage.is_empty());
    assert!(damage.area() < 4_800.0);
    let idle = step(&mut ui, &mut text);
    assert!(super::cpu_frame_damage(&ui, idle, false).is_empty());
}

#[cfg(feature = "backend-cpu")]
#[test]
fn cpu_presenter_repaints_an_unchanged_root_when_returning_to_it() {
    use crate::cpu::{HeadlessCpuPresenter, PresentFrame};
    use fret_render::Color;

    struct App;
    impl HostApp for App {}

    let size = [16, 8];
    let mut tree = UiTree::new();
    let [root_a, root_b] = [Color::WHITE, Color::BLACK].map(|background| {
        tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(size[0] as f32);
                style.height = Length::Px(size[1] as f32);
                style.background = background;
            }),
        )
    });
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root_a);
    let mut text = TextLayoutCache::new();
    let mut extracted = None;
    let mut presenter = HeadlessCpuPresenter::default();
    ui.paint_cache.enable_damage_tracking();

    for (index, (root, expected)) in [
        (root_a, [255; 4]),
        (root_b, [0, 0, 0, 255]),
        (root_a, [255; 4]),
        (root_a, [255; 4]),
    ]
    .into_iter()
    .enumerate()
    {
        ui.root = root;
        let mut input =
            SurfaceFrameInput::new(root, ViewportMetrics::new(size.map(|n| n as f32)), 1.0, 0.0);
        let result = super::step_surface_frame(
            &mut extracted,
            SURFACE,
            &mut ui,
            &mut App,
            &mut text,
            &mut input,
        )
        .unwrap();
        if index == 2 {
            assert!(result.repainted);
            assert!(ui.paint_cache.damage_region().is_empty());
        }
        let stats = presenter.present(PresentFrame {
            list: ui.draw_list(),
            size,
            scale_factor: 1.0,
            damage: super::cpu_frame_damage(&ui, result, input.force_extract),
            fonts: &text,
        });
        assert_eq!(
            stats.pixels_touched,
            if index < 3 {
                (size[0] * size[1]) as usize
            } else {
                0
            },
            "frame {index}"
        );
        for (pixel_index, &pixel) in presenter.pixels().as_chunks::<4>().0.iter().enumerate() {
            assert_eq!(pixel, expected, "frame {index}, pixel {pixel_index}");
        }
    }
}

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
        _: &mut TextLayoutCache,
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
fn native_host_decides_before_publishing_modal_dismissal() {
    use fret_core::behaviors::{DismissAttempt, DismissReason, Layer, LayerKind, PlacementTarget};
    use fret_core::layout::{LayoutPass, RootSizing};
    use fret_core::{ActionId, EventKind, PointerButton, UiAction};

    struct App {
        allow: bool,
        observations: Vec<(DismissAttempt, Option<NodeId>, String)>,
        actions: Vec<UiAction>,
    }

    impl HostApp for App {
        fn accept_dismiss_attempt(
            &mut self,
            surface: SurfaceId,
            ui: &HostedSurface,
            attempt: DismissAttempt,
        ) -> bool {
            assert_eq!(surface, SURFACE);
            assert!(ui.tree.layers().contains(attempt.root));
            assert!(ui.tree.pending_actions().is_empty());
            let focus = ui.tree.focused();
            let draft = ui.tree.text_edit(focus.unwrap()).unwrap().draft();
            self.observations.push((attempt, focus, draft.to_owned()));
            self.allow
        }

        fn unhandled_action(&mut self, surface: SurfaceId, action: UiAction) {
            assert_eq!(surface, SURFACE);
            self.actions.push(action);
        }
    }

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let previous = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
                style.width = Length::Px(20.0);
                style.height = Length::Px(20.0);
            }),
        )
        .unwrap();
    let modal = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = Length::Px(50.0);
        }),
    );
    let field = tree
        .spawn_child(
            modal,
            NodeKind::Text("Saved".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(field, Some(Default::default()));
    tree.set_event_actions(modal, &[(EventKind::Dismiss, ActionId(1))]);
    assert!(tree.set_focus_in(root, previous));
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(field);
            layer.placement_target = Some(PlacementTarget::ViewportCenter);
            layer.dismiss_on_backdrop = true;
        }),
    )
    .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 120.0])).for_root(root, RootSizing::Surface),
    );
    assert!(
        tree.dispatch(
            root,
            InputEvent::TextCommit(" edit".into()),
            Default::default()
        )
        .consumed
    );
    let draft = tree.text_edit(field).unwrap().draft().to_owned();
    assert_ne!(draft, "Saved");
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    let mut app = App {
        allow: false,
        observations: Vec::new(),
        actions: Vec::new(),
    };
    let mut clipboard = ClipboardService::default();
    let point = [5.0, 5.0];

    for (index, allow) in [false, true].into_iter().enumerate() {
        app.allow = allow;
        let down = InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        };
        let mut response = ui.tree.dispatch(root, down.clone(), Default::default());
        assert!(response.consumed);
        assert!(
            drain_actions(
                &mut app,
                &mut clipboard,
                (crate::dock::HostWindowId::PRIMARY, SURFACE),
                &mut ui,
                Some(&down),
                &mut response,
                &mut text,
            )
            .is_empty()
        );
        assert_eq!(app.observations.len(), index);
        let up = InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        };
        let mut response = ui.tree.dispatch(root, up.clone(), Default::default());
        assert!(response.consumed);
        assert!(
            drain_actions(
                &mut app,
                &mut clipboard,
                (crate::dock::HostWindowId::PRIMARY, SURFACE),
                &mut ui,
                Some(&up),
                &mut response,
                &mut text,
            )
            .is_empty()
        );
        let (attempt, focus, observed_draft) = app.observations.last().unwrap();
        assert_eq!(
            (attempt.root, attempt.surface, attempt.reason),
            (modal, root, DismissReason::Backdrop)
        );
        assert_eq!(*focus, Some(field));
        assert_eq!(observed_draft, &draft);
        if !allow {
            assert_eq!(ui.tree.focused(), Some(field));
            assert_eq!(ui.tree.text_edit(field).unwrap().draft(), draft);
            assert!(app.actions.is_empty());
        }
    }
    assert_eq!(app.observations.len(), 2);
    assert!(!ui.tree.layers().contains(modal));
    assert_eq!(ui.tree.focused(), Some(previous));
    assert!(
        matches!(app.actions.as_slice(), [UiAction::Trigger { source, action: ActionId(1), .. }] if *source == modal)
    );
}

#[test]
fn embedded_default_frame_paints_the_retained_scrollbar_and_the_host_overlay() {
    use fret_base::CONTROL_TAGS;
    use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
    use fret_render::Color;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(
        r##"
        template Main {
            scroll_bar id=area width=120 height=100 visibility=always min-thumb-length=48 {
                scroll_view part=viewport width=120 height=100 focusable=#false scroll-axis=vertical {
                    box width=120 height=400 flex-shrink=0
                }
                box part=track width=7 height=100 {
                    box part=thumb width=7 bg="#ffffff"
                }
            }
        }
        "##,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap()
    .mount(
        &mut tree,
        &mut store,
        "Main",
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let root = mount.root();
    let mut ui = HostedSurface::new(tree, store, Default::default(), root);
    let mut text = TextLayoutCache::new();
    ui.controls
        .attach(&mut ui.tree, &mut ui.store, &mount)
        .unwrap();
    let mut app = ExternalWidget {
        id: root,
        payload: 42,
        resolve_cursor: Box::new(|_, _| None),
    };
    let mut input = SurfaceFrameInput::new(root, ViewportMetrics::new([120.0, 100.0]), 1.0, 0.0);
    assert!(
        ui.step_with_overlay(input, &mut text, [&mut mount], &mut app)
            .unwrap()
            .repainted
    );

    let assert_paint = |ui: &HostedSurface, expected_payload| {
        let commands = ui.draw_list().commands();
        let scrollbar = commands
            .iter()
            .position(|cmd| {
                matches!(cmd,
                    DrawCmd::SdfQuad { bounds, fill, .. }
                        if *fill == Color::WHITE && bounds.width == 7.0 && bounds.height == 48.0
                )
            })
            .expect("built-in thumb in the embedded draw list");
        let DrawCmd::CustomMaterial {
            material: OVERLAY,
            payload,
            ..
        } = commands.last().unwrap()
        else {
            panic!("host overlay must follow the retained scrollbar");
        };
        assert!(scrollbar + 1 < commands.len());
        assert_eq!(
            ui.draw_list().material_payload(*payload),
            Some(&[expected_payload][..])
        );
    };
    assert_paint(&ui, 42);
    app.payload = 43;
    input.force_extract = true;
    assert!(
        ui.step_with_app(SURFACE, input, &mut text, &mut app)
            .unwrap()
            .repainted
    );
    assert_paint(&ui, 43);
}

#[test]
fn external_widget_requests_one_on_demand_repaint_from_input_and_from_a_frame() {
    let (mut ui, mut app, input) = fixture();
    let mut text = TextLayoutCache::new();
    let result = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(result.repainted);
    assert_eq!(overlay_payload(&ui), &[0]);
    assert!(!redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));

    let event = InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: [10.0, 10.0],
        delta: [1.0, 0.0],
    };
    assert!(
        drain_actions(
            &mut app,
            &mut ClipboardService::default(),
            (crate::dock::HostWindowId::PRIMARY, SURFACE),
            &mut ui,
            Some(&event),
            &mut InputResponse::default(),
            &mut text,
        )
        .is_empty()
    );
    assert!(!ui.tree.has_dirty_visuals());
    assert!(redraw_after_input(&ui.tree, false));

    assert!(ui.tree.take_anim_frame_request());
    let result = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(result.repainted);
    assert_eq!(overlay_payload(&ui), &[1]);
    assert!(!redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));

    app.payload = 2;
    ui.tree.request_anim_frame(ui.root);
    let result = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(!result.repainted);
    assert_eq!(overlay_payload(&ui), &[1]);
    assert!(redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
    let result = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(result.repainted);
    assert_eq!(overlay_payload(&ui), &[2]);
    assert!(!redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
    assert!(!redraw_after_input(&ui.tree, false));
}

#[test]
fn on_demand_resize_schedules_a_frame_for_settled_layout_bindings() {
    use fret_data::{
        DataStore,
        blueprint::parse_blueprint,
        patch::{MountedBlueprint, mount_blueprint},
    };

    struct App(MountedBlueprint);
    impl HostApp for App {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
            std::iter::once(&mut self.0)
        }
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(r#"template Main { text id=size width="100vw" "{$self.width}"; }"#)
            .unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mounted.root();
    let label = tree.find_by_key(root, "size").unwrap();
    let mut ui = HostedSurface::new(tree, store, Default::default(), root);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    let mut app = App(mounted);

    for width in [100.0, 200.0] {
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([width, 30.0]), 1.0, 0.0);
        let result = ui
            .step_with_app(SURFACE, input, &mut text, &mut app)
            .unwrap();
        assert!(!ui.tree.has_active_animations());
        assert!(redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
        let result = ui
            .step_with_app(SURFACE, input, &mut text, &mut app)
            .unwrap();
        assert!(
            matches!(ui.tree.kind(label), Some(NodeKind::Text(value)) if value.as_str() == width.to_string())
        );
        assert!(!redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
    }
}

#[test]
fn hosted_cursor_uses_application_coordinates_after_synthetic_hover() {
    let (mut ui, mut app, input) = fixture();
    let mut text = TextLayoutCache::new();
    let _ = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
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
    let _ = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.cursor_with_app(SURFACE, &app), CursorIcon::Crosshair);
}

#[test]
fn property_row_aligns_a_mixed_font_label_and_numeric_editor() {
    use fret_base::BaseRuntime;
    use fret_core::{layout::LayoutPass, paint::PaintCache};
    use fret_data::{DataStore, UiValue, parse_blueprint};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = BaseRuntime::default()
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
    template PropertyRow {
        box flex-direction=row {
            text "Samples" id=label
            text_input id=field value="16"
        }
    }
    "#,
            )
            .unwrap(),
            "PropertyRow",
            Default::default(),
        )
        .unwrap();
    let label = tree.find_by_key(mount.root(), "label").unwrap();
    let field = tree.find_by_key(mount.root(), "field").unwrap();
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    assert!(
        text.register_font_bytes(include_bytes!(
            "../../../../kits/fret-test/tests/fixtures/FiraMono-subset.ttf"
        )) > 0
    );
    for (id, family, size) in [(label, "Noto Sans", 15), (field, "Fira Mono", 20)] {
        let mut node = tree.node_mut(id).unwrap();
        assert!(node.apply_property("align-self", &UiValue::Str("baseline".into())));
        assert!(node.apply_property("font-family", &UiValue::Str(family.into())));
        assert!(node.apply_property("font-size", &UiValue::I64(size)));
    }
    let mut draw = DrawList::new();
    let mut paint = PaintCache::new();
    for scale in [1.0, 1.5, 2.0] {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([320.0, 240.0])).with_text(&mut text, scale),
        );
        let [label, number] = [label, field].map(|id| {
            fret_core::paint::extract_draw_list(&tree, id, &mut text, &mut paint, scale, &mut draw);
            draw.glyphs()[0]
        });
        assert_ne!(label.key.font_id, number.key.font_id);
        assert!(
            (label.y - number.y).abs() < 0.001,
            "{label:?} vs {number:?}"
        );
    }
}

#[test]
fn a_transferred_surface_retires_input_and_grafts_a_fresh_accessibility_tree() {
    use crate::a11y::Accessibility;
    use crate::dock::{Dockspace, HostWindowId, PresentationReceipt};
    use crate::session::window::SurfaceCoordinates;
    use accesskit::{Action, ActionRequest, NodeId as AccessId, Role};
    use fret_core::{
        ActionId, ChangeSource, PointerButton, SeatId, UiAction, input::PointerCapture,
    };

    #[derive(Default)]
    struct ActionLog(Vec<(SurfaceId, UiAction)>);

    impl HostApp for ActionLog {
        fn unhandled_action(&mut self, surface: SurfaceId, action: UiAction) {
            self.0.push((surface, action));
        }
    }

    let (mut ui, mut app, input) = fixture();
    let mut text = TextLayoutCache::new();
    let _ = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    ui.tree
        .set_click_action(ui.root, Some(fret_core::ActionId(7)));
    ui.tree
        .node_mut(ui.root)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
        .unwrap();
    assert!(ui.tree.set_focus_in(ui.root, ui.root));
    assert!(ui.tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: ui.root,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    let mut dock = Dockspace::default();
    let [source, destination] = [HostWindowId::PRIMARY, HostWindowId(2)];
    assert!(dock.register(SURFACE, source));
    let ticket = dock.begin_presentation(SURFACE, destination).unwrap();
    let mut bridges = [Accessibility::default(), Accessibility::default()];
    for bridge in &mut bridges {
        bridge.set_active(true);
    }
    let mut consumers = [Consumer::default(), Consumer::default()];
    let coordinates = SurfaceCoordinates::new([100, 30], 1.0, 1.0);
    consumers[0].publish(&mut bridges[0], Some(&mut ui), coordinates, &mut text);
    consumers[1].publish(&mut bridges[1], None, coordinates, &mut text);
    let old_tree = ui.tree_id;
    let origin = ui.surface_origin();
    let root_id = AccessId(ui.tree.semantics_id(ui.root));
    assert_eq!(
        consumers[0].tree().state().focus().unwrap().locate(),
        (root_id, old_tree)
    );
    assert_eq!(consumers[1].tree().state().root().child_ids().len(), 0);

    ui.tree.emit_trigger(
        ui.root,
        ActionId(8),
        None,
        ChangeSource::Programmatic,
        SeatId::PRIMARY,
    );
    assert!(
        dock.acknowledge(ticket, PresentationReceipt::Presented(destination))
            .is_some()
    );
    consumers[0].publish(&mut bridges[0], None, coordinates, &mut text);
    ui.suspend_for_transfer();
    assert_eq!(dock.window(SURFACE), Some(destination));
    assert_eq!(ui.surface_origin(), origin);
    let mut delivered = ActionLog::default();
    let mut response = InputResponse::default();
    drain_actions(
        &mut delivered,
        &mut ClipboardService::default(),
        (crate::dock::HostWindowId::PRIMARY, SURFACE),
        &mut ui,
        None,
        &mut response,
        &mut text,
    );
    assert!(
        matches!(delivered.0.as_slice(), [(SURFACE, UiAction::Trigger { action: ActionId(8), surface, .. })] if *surface == origin)
    );
    assert_eq!(ui.tree.focused(), Some(ui.root));
    assert!(!ui.tree.window_has_focus(ui.root));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(response.pointer_lock, Some(false));
    let source_root = consumers[0].tree().state().root();
    assert_eq!(source_root.role(), Role::Window);
    assert_eq!(source_root.child_ids().len(), 0);
    assert!(
        consumers[0]
            .tree()
            .state()
            .node_by_tree_local_id(root_id, old_tree)
            .is_none()
    );
    let click = |target_tree| ActionRequest {
        action: Action::Click,
        target_tree,
        target_node: root_id,
        data: None,
    };
    assert!(!ui.accessibility_action(SURFACE, &mut app, &bridges[0], click(old_tree)));
    assert!(!ui.accessibility_action(SURFACE, &mut app, &bridges[1], click(old_tree)));
    let _ = ui
        .tree
        .dispatch(ui.root, InputEvent::WindowFocus(true), Default::default());
    consumers[1].publish(&mut bridges[1], Some(&mut ui), coordinates, &mut text);
    let new_tree = ui.tree_id;
    assert_ne!(old_tree, new_tree);
    assert_eq!(
        consumers[1].tree().state().focus().unwrap().locate(),
        (root_id, new_tree)
    );
    assert!(!ui.accessibility_action(SURFACE, &mut app, &bridges[1], click(old_tree)));
    assert!(ui.accessibility_action(SURFACE, &mut app, &bridges[1], click(new_tree)));
    assert!(
        matches!(ui.tree.pending_actions(), [UiAction::Trigger { action: ActionId(7), surface, .. }] if *surface == origin)
    );
}

#[derive(Default)]
struct Consumer {
    tree: Option<accesskit_consumer::Tree>,
    updates: usize,
}

impl Consumer {
    fn publish(
        &mut self,
        bridge: &mut crate::a11y::Accessibility,
        ui: Option<&mut HostedSurface>,
        coordinates: crate::session::SurfaceCoordinates,
        text: &mut TextLayoutCache,
    ) {
        use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
        struct IgnoreChanges;
        impl TreeChangeHandler for IgnoreChanges {
            fn node_added(&mut self, _: &NodeRef<'_>) {}
            fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
            fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
            fn node_removed(&mut self, _: &NodeRef<'_>) {}
        }
        crate::session::window::publish_accessibility(bridge, ui, coordinates, text, |produce| {
            let update = produce();
            self.updates += 1;
            if let Some(tree) = &mut self.tree {
                tree.update_and_process_changes(update, &mut IgnoreChanges);
            } else {
                self.tree = Some(Tree::new(update, true));
            }
        });
    }

    fn tree(&self) -> &accesskit_consumer::Tree {
        self.tree.as_ref().unwrap()
    }
}

#[test]
fn idle_semantic_flush_keeps_pending_work_and_withholds_partial_updates() {
    use crate::a11y::Accessibility;
    use crate::session::{HostError, SurfaceCoordinates, UiSurfaceRuntime};
    use accesskit::NodeId as AccessId;
    use fret_core::semantics::{SemanticsNode, SemanticsRole};
    use fret_data::BlueprintError;

    fn set_label(tree: &mut UiTree, status: NodeId, label: &str) {
        tree.node_mut(status)
            .unwrap()
            .set_semantics(Some(SemanticsNode::default().with(|node| {
                node.role = SemanticsRole::Status;
                node.label = Some(label.into());
            })))
            .unwrap();
    }

    struct App {
        status: NodeId,
        fail_next: bool,
    }
    impl HostApp for App {
        fn flush_surface_mounts(
            &mut self,
            surface: SurfaceId,
            runtime: &mut UiSurfaceRuntime<'_>,
        ) -> Result<(), BlueprintError> {
            assert_eq!(surface, SURFACE);
            if std::mem::take(&mut self.fail_next) {
                set_label(runtime.frame.tree, self.status, "Partial");
                return Err(BlueprintError::new(
                    Default::default(),
                    "status refresh failed",
                ));
            }
            set_label(runtime.frame.tree, self.status, "Saved");
            Ok(())
        }
    }

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let status = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    set_label(&mut tree, status, "Idle");
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    let coordinates = SurfaceCoordinates::new([100, 30], 1.0, 1.0);
    ui.layout(coordinates.surface(), &mut text);
    let (node_id, tree_id) = (AccessId(ui.tree.semantics_id(status)), ui.tree_id);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut consumer = Consumer::default();
    consumer.publish(&mut bridge, Some(&mut ui), coordinates, &mut text);
    let updates = consumer.updates;
    let assert_label = |consumer: &Consumer, label| {
        let status = consumer
            .tree()
            .state()
            .node_by_tree_local_id(node_id, tree_id)
            .unwrap();
        assert_eq!(status.label().as_deref(), Some(label));
    };
    let mut publish =
        |ui: &mut HostedSurface, pending: &mut bool, app: &mut App, consumer: &mut Consumer| {
            let (ui, _) =
                super::flush_active_semantics(Some((SURFACE, ui)), pending, app, &mut text)?;
            consumer.publish(&mut bridge, ui, coordinates, &mut text);
            Ok::<(), HostError>(())
        };
    let mut pending = true;
    let mut app = App {
        status,
        fail_next: true,
    };
    assert!(matches!(
        publish(&mut ui, &mut pending, &mut app, &mut consumer),
        Err(HostError::Blueprint(_))
    ));
    assert!(pending);
    assert_eq!(consumer.updates, updates);
    assert_label(&consumer, "Idle");

    publish(&mut ui, &mut pending, &mut app, &mut consumer).unwrap();
    assert!(!pending);
    assert_eq!(consumer.updates, updates + 1);
    assert_label(&consumer, "Saved");
}

#[test]
fn idle_status_is_coalesced_per_window_without_a_gpu_submission() {
    use crate::a11y::Accessibility;
    use crate::session::{HostConfig, HostSession, SurfaceCoordinates};
    use accesskit::{Live, NodeId as AccessId, Role};
    use fret_core::semantics::{LiveRegion, SemanticsNode, SemanticsRole};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let status = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let set_label = |ui: &mut HostedSurface, label: &str| {
        ui.tree
            .node_mut(status)
            .unwrap()
            .set_semantics(Some(SemanticsNode::default().with(|node| {
                node.role = SemanticsRole::Status;
                node.live = Some(LiveRegion::Polite);
                node.label = Some(label.into());
            })))
            .unwrap();
    };
    set_label(&mut ui, "Idle");
    let coordinates = SurfaceCoordinates::new([100, 30], 1.0, 1.0);

    let mut host = HostSession::new(HostConfig::default(), ui);
    let ui = &mut host.surfaces.get_mut(&SURFACE).unwrap().0;
    ui.layout(coordinates.surface(), &mut host.text);
    ui.tree.clear_dirty();
    host.ensure_gpu(None)
        .expect("GPU for native submission counter");
    let gpu = host.gpu.as_mut().unwrap();
    let encoder = gpu.device.create_command_encoder(&Default::default());
    let submission = gpu.submissions.submit(&gpu.queue, encoder.finish());
    gpu.device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(5)),
        })
        .unwrap();
    assert_eq!(gpu.window_submissions(), 1);

    let ui = &mut host.surfaces.get_mut(&SURFACE).unwrap().0;
    let text = &mut host.text;
    let [mut front, mut sibling] = [Accessibility::default(), Accessibility::default()];
    front.set_active(true);
    sibling.set_active(true);
    let [mut first, mut second] = [Consumer::default(), Consumer::default()];
    first.publish(&mut front, Some(ui), coordinates, text);
    second.publish(&mut sibling, None, coordinates, text);
    let updates = first.updates;
    set_label(ui, "Saving");
    set_label(ui, "Saved");
    assert!(!redraw_after_input(&ui.tree, false));
    first.publish(&mut front, Some(ui), coordinates, text);
    first.publish(&mut front, Some(ui), coordinates, text);
    second.publish(&mut sibling, None, coordinates, text);

    assert_eq!(first.updates, updates + 1);
    assert_eq!(second.updates, 1);
    let status = first
        .tree()
        .state()
        .node_by_tree_local_id(AccessId(ui.tree.semantics_id(status)), ui.tree_id)
        .unwrap();
    assert_eq!(status.role(), Role::Status);
    assert_eq!(status.label().as_deref(), Some("Saved"));
    assert_eq!(status.live(), Live::Polite);
    assert_eq!(gpu.window_submissions(), 1);
}

#[cfg(feature = "devtools")]
#[test]
fn f12_is_opt_in_and_closing_the_inspector_restores_the_application_observer() {
    use fret_core::input::{KeyCode, KeyStroke};
    use fret_core::observe::{CoreFrameStats, UiObserver};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Observer(Arc<AtomicUsize>);
    impl UiObserver for Observer {
        fn on_frame(&self, _: CoreFrameStats) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let (mut ui, mut app, input) = fixture();
    let mut text = crate::session::native_fonts();
    let frames = Arc::new(AtomicUsize::new(0));
    let observer: Arc<dyn UiObserver> = Arc::new(Observer(frames.clone()));
    ui.tree.set_observer(Some(observer.clone()));
    let key = |repeat| InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Function(12), Default::default()),
        repeat,
    };
    assert!(
        !ui.inspector_input(SURFACE, &mut app, false, &key(false))
            .unwrap()
    );
    assert_eq!(ui.tree.surface_layers(ui.root).count(), 0);
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, &key(false))
            .unwrap()
    );
    assert!(ui.inspector.is_open());
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, &key(true))
            .unwrap()
    );
    assert!(ui.inspector.is_open());
    let _ = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(frames.load(Ordering::Relaxed), 1);
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, &key(false))
            .unwrap()
    );
    assert_eq!(ui.tree.surface_layers(ui.root).count(), 0);
    assert!(!ui.inspector.is_open());
    assert!(Arc::ptr_eq(ui.tree.observer().unwrap(), &observer));
}

#[cfg(feature = "devtools")]
#[test]
fn devtools_detaches_when_the_surface_tree_or_store_is_replaced() {
    use fret_core::{
        KeyCode, KeyStroke,
        observe::{CoreFrameStats, UiObserver},
    };
    use std::sync::Arc;

    struct Observer;
    impl UiObserver for Observer {
        fn on_frame(&self, _: CoreFrameStats) {}
    }

    let f12 = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Function(12), Default::default()),
        repeat: false,
    };
    for replace_tree in [false, true] {
        for redraw_first in [false, true] {
            let (mut ui, mut app, input) = fixture();
            let mut text = TextLayoutCache::new();
            let observer: Arc<dyn UiObserver> = Arc::new(Observer);
            ui.tree.set_observer(Some(observer.clone()));
            assert!(ui.inspector_input(SURFACE, &mut app, true, &f12).unwrap());
            let pick = ui.tree.find_by_key(ui.root, "pick").unwrap();
            let node_count = ui.tree.len();
            if replace_tree {
                ui.tree = UiTree::new();
                ui.root = ui.tree.spawn(NodeKind::Box, NodeStyle::default());
                ui.tree.set_observer(Some(observer.clone()));
            } else {
                ui.store = fret_data::DataStore::new();
            }
            if redraw_first {
                ui.step_with_app(SURFACE, input, &mut text, &mut app)
                    .unwrap();
            } else {
                assert!(ui.inspector_input(SURFACE, &mut app, true, &f12).unwrap());
            }
            assert!(!ui.inspector.is_open());
            assert!(Arc::ptr_eq(ui.tree.observer().unwrap(), &observer));
            assert_eq!(ui.tree.surface_layers(ui.root).count(), 0);
            if !replace_tree {
                assert!(ui.tree.kind(pick).is_none());
                assert!(ui.tree.len() < node_count);
            }
            assert!(ui.inspector_input(SURFACE, &mut app, true, &f12).unwrap());
            assert!(ui.inspector.is_open());
            ui.step_with_app(SURFACE, input, &mut text, &mut app)
                .unwrap();
        }
    }
}

#[cfg(feature = "devtools")]
#[test]
fn devtools_pick_is_clickable_above_a_modal() {
    use crate::session::input::surface_input;
    use fret_core::{
        KeyCode, KeyStroke, PointerButton,
        behaviors::{Layer, LayerKind},
        input::PointerPhase,
    };

    let (mut ui, mut app, input) = fixture();
    let mut text = crate::session::native_fonts();
    let modal = ui
        .tree
        .spawn_child(ui.root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    ui.tree
        .open_layer(ui.root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    let f12 = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Function(12), Default::default()),
        repeat: false,
    };
    assert!(ui.inspector_input(SURFACE, &mut app, true, &f12).unwrap());
    let input = SurfaceFrameInput::new(
        ui.root,
        ViewportMetrics::new([640.0, 480.0]),
        1.0,
        input.delta_seconds,
    );
    ui.step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    let top = ui.tree.surface_layers(ui.root).next_back().unwrap();
    assert_eq!(top.kind, LayerKind::Persistent);
    let pick = ui.tree.find_by_key(ui.root, "pick").unwrap();
    let bounds = ui.tree.bounds(pick).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let event = phase.at(PointerId::Mouse, point);
        let response = surface_input(&mut ui, &event, |_| None);
        ui.inspector_actions(SURFACE, &mut app, Some(&event), &response)
            .unwrap();
    }
    let select = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [1.0, 1.0]);
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, &select)
            .unwrap()
    );
    assert_eq!(ui.tree.layer_surface(top.root), Some(ui.root));
    assert!(ui.inspector_input(SURFACE, &mut app, true, &f12).unwrap());
    assert_eq!(
        ui.tree
            .surface_layers(ui.root)
            .map(|layer| layer.root)
            .collect::<Vec<_>>(),
        [modal]
    );
}
