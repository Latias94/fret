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
use crate::SurfaceId;
use crate::session::driver::input::redraw_after_input;
use crate::session::{
    ClipboardService, HostApp, HostedSurface, RedrawPolicy, driver::drain_actions,
};

const SURFACE: SurfaceId = SurfaceId::ROOT;
const CONTENT: MaterialId = MaterialId(1);
const OVERLAY: MaterialId = MaterialId(2);

#[cfg(feature = "backend-wgpu")]
#[test]
fn static_gpu_redraw_publishes_recorded_stats_until_glyphs_settle() {
    use super::recorded_frame;
    use fret_render::{BlendMode, Color, Corners, Icon, IconPath, IconStyle, UiSurface};
    use fret_wgpu::{BackdropSource, PassTargetKey, UiRenderPass, WgpuUiRenderer};

    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::NOOP;
    descriptor.backend_options.noop = wgpu::NoopBackendOptions::enabled();
    let adapter =
        pollster::block_on(wgpu::Instance::new(descriptor).request_adapter(&Default::default()))
            .unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_max_new_glyphs_per_frame(1.try_into().unwrap());
    let mut pass_state = renderer.create_pass_state();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = PassTargetKey::new(format);
    let surface = UiSurface::Offscreen {
        width: 64.0,
        height: 64.0,
        scale_factor: 1.0,
    };
    let color = device
        .create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());

    let bounds = Rect::new(4.0, 4.0, 56.0, 56.0);
    let mut list = DrawList::new();
    list.push_quad(
        bounds,
        Color::WHITE,
        Default::default(),
        1.0,
        Default::default(),
    );
    list.push(DrawCmd::PushLayer {
        opacity: 0.75,
        blend_mode: BlendMode::SrcOver,
        bounds,
        color_matrix: None,
    });
    let icon = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
    list.push_icon(&icon, Rect::new(8.0, 8.0, 12.0, 12.0), Color::WHITE);
    list.push_icon(&icon, Rect::new(28.0, 8.0, 16.0, 16.0), Color::WHITE);
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::BackdropBlur {
        bounds,
        corners: Corners::default(),
        radius: 4.0,
        opacity: 1.0,
        saturation: 1.0,
    });

    for (glyphs, expect_redraw) in [(1, true), (2, false)] {
        let prepared = renderer
            .prepare(&mut pass_state, &queue, &list, target, surface)
            .unwrap();
        assert_eq!(prepared.glyph_instances, glyphs);
        assert_eq!(
            (
                prepared.layer_pass_count,
                prepared.filter_pass_count,
                prepared.backdrop_copy_bytes
            ),
            (0, 0, 0)
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer
            .prepare_layers(
                &mut pass_state,
                &mut encoder,
                [64; 2],
                BackdropSource::Clear(wgpu::Color::TRANSPARENT),
            )
            .unwrap();
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            renderer
                .render_screen(&pass_state, &mut UiRenderPass::new(&mut pass, [64; 2]))
                .unwrap();
        }
        queue.submit([encoder.finish()]);
        let mut redraw = false;
        let stats = recorded_frame(&pass_state, &mut redraw);
        assert_eq!(redraw, expect_redraw);
        assert_eq!((stats.layer_pass_count, stats.filter_pass_count), (2, 2));
        assert!(stats.backdrop_copy_bytes > 0);
        assert!(stats.peak_offscreen_attachment_bytes >= 64 * 64 * 4);
    }
}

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
        @fret(1)

        action rename(key: RowKey, label: String)

        component Outline() wraps headless::TreeView {
            event rename(key: RowKey, label: String)

            col &outline(
                key: "outline",
                row_height: 20,
                row_template: "Row",
                row_capacity: 8,
                w: 120dp,
                h: 60dp,
            ) {
                scroll_view &rows(key: "rows", axis: .y, w: 120dp, h: 60dp) as part viewport {
                    host_slot &content(key: "content", w: 120dp, h: .fit) as part content
                }
            }
        }

        export component Main() {
            Outline {
                on rename(key: row, label: label) => emit rename(key: row, label: label)
            }
        }

        export component Row() {
            state row_key: RowKey = 0u64
            state label: String = ""

                row(w: 120dp, h: 20dp) as export part item: Skin<Paint> {
                    text_input &rename(
                        key: "rename", w: 100dp, h: 20dp, select_all_on_focus: true, clear_on_escape: false,
                    )
                        as export part input: Skin<Paint, Typography>
            }
        }
        "#,
    );
    let outline = ui.tree.find_by_key(ui.root, "outline").unwrap();
    let control = ui.controls.control(outline).unwrap();
    ui.controls
        .set_tree_view_rows_by_key(
            &mut ui.tree,
            &mut ui.store,
            control,
            (0..100).map(|index| {
                fret_base::TreeRow::new_typed(
                    fret_base::RowKey::Uint(index),
                    format!("Row {index}"),
                )
            }),
        )
        .unwrap();
    (ui, app, input, control)
}

#[test]
fn pointer_input_reconciles_virtual_rows_after_programmatic_scroll() {
    use crate::session::input::surface_input;
    use fret_base::RowKey;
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
            .row_node_by_key(&RowKey::Uint(40))
            .is_none()
    );
    assert!(ui.tree.set_scroll_offset(viewport, [0.0, 800.0]));
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 800.0]);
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
        .row_node_by_key(&RowKey::Uint(40))
        .unwrap_or_else(|| {
            panic!(
                "row 40 not mounted at offset {:?}, mounted rows: {:?}",
                ui.tree.scroll_offset(viewport),
                ui.controls
                    .tree_view(control)
                    .unwrap()
                    .mounted_rows()
                    .collect::<Vec<_>>()
            )
        });
    let hit = surface_input(&mut ui, &press, |_| None).target.unwrap();
    assert!(std::iter::successors(Some(hit), |&node| ui.tree.parent(node)).any(|node| node == row));
}

#[test]
fn relayout_preserves_the_tree_view_rename_draft() {
    use crate::session::input::surface_input;
    use fret_base::RowKey;
    use fret_core::{KeyCode, KeyStroke, SeatId, UiAction};

    let (mut ui, mut app, input, control) = tree_view_fixture();
    let mut text = TextLayoutCache::new();
    ui.step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(ui.controls.rename_tree_row_by_key(
        &mut ui.tree,
        &mut ui.store,
        ui.root,
        control,
        &RowKey::Uint(0),
        SeatId::PRIMARY
    ));
    let editor = ui.tree.focused().unwrap();
    let len = ui
        .tree
        .text_edit(editor)
        .unwrap()
        .draft()
        .encode_utf16()
        .count();
    assert!(ui.tree.set_text_selection_utf16(editor, [0, len]));
    let response = surface_input(&mut ui, &InputEvent::TextCommit("Renamed".into()), |_| None);
    assert!(
        response.consumed,
        "{response:?}; {:?}",
        ui.tree.text_edit(editor)
    );
    assert_eq!(
        ui.tree.text_edit(editor).map(|edit| edit.draft()),
        Some("Renamed")
    );
    let tree = ui.tree.id();
    let resized = SurfaceFrameInput::new(ui.root, ViewportMetrics::new([400.0, 320.0]), 1.0, 0.0);
    ui.step_with_app(SURFACE, resized, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.id(), tree);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.text_edit(editor).map(|edit| edit.draft()),
        Some("Renamed")
    );
    let confirm = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    };
    assert!(surface_input(&mut ui, &confirm, |_| None).consumed);
    let batch = ui.store.publish_frame(&mut ui.tree, [&mut app.0]).unwrap();
    assert!(batch.into_actions().any(|action| matches!(action,
        UiAction::Trigger { action, payload: Some(payload), .. }
            if ui.store.action_interner().resolve(action) == Some("rename")
                && payload.as_object().and_then(|fields| fields.get("label")).and_then(|value| value.as_str()) == Some("Renamed")
    )));
}

#[test]
fn plain_button_space_press_stays_idle_and_an_intercepted_release_cancels_it() {
    use crate::session::input::{surface_input, surface_input_after_intercept};
    use fret_core::{InputOrigin, KeyCode, KeyStroke, PseudoState};

    let (mut ui, mut app, input) = mount_controls(
        r#"
        @fret(1)
        action pressed()

        export component Main() {
            base_button {
                on press => emit pressed()
                frame &hit(key: "hit", w: 100dp, h: 24dp) as part trigger
            }
        }
    "#,
    );
    let mut text = TextLayoutCache::new();
    let hit = ui.tree.find_by_key(ui.root, "hit").unwrap();
    assert!(ui.tree.set_focus_in(ui.root, hit));
    let stroke = KeyStroke::logical(KeyCode::Space, Default::default());
    let down = InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    };
    let up = InputEvent::KeyUp { stroke };
    assert!(surface_input(&mut ui, &down, |_| None).consumed);
    assert!(ui.tree.pseudo_state(hit).contains(PseudoState::ACTIVE));
    let frame = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert!(!frame.motion_busy);
    assert!(ui.tree.pseudo_state(hit).contains(PseudoState::ACTIVE));

    assert!(
        surface_input_after_intercept(&mut ui, &up, InputOrigin::Real, true, |_| None).is_none()
    );
    assert!(!ui.tree.pseudo_state(hit).contains(PseudoState::ACTIVE));
    assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
    assert!(surface_input(&mut ui, &down, |_| None).consumed);
    assert!(surface_input(&mut ui, &up, |_| None).consumed);
    assert_eq!(ui.store.drain_actions(&mut ui.tree).len(), 1);
}

#[test]
fn redraw_admits_one_batch_and_flushes_diagnostics_in_stage_order() {
    use fret_core::{FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, TreeId};
    use std::sync::{Arc, Mutex};

    type StageBatch = (u64, FrameStage, Vec<FrameDiagnosticRecord>);
    #[derive(Default)]
    struct Sink(Mutex<Vec<StageBatch>>);

    impl FrameDiagnosticSink for Sink {
        fn on_stage_boundary(
            &self,
            _: TreeId,
            epoch: u64,
            stage: FrameStage,
            records: &[FrameDiagnosticRecord],
        ) {
            self.0
                .lock()
                .unwrap()
                .push((epoch, stage, records.to_vec()));
        }
    }

    let (mut ui, mut app, input) = mount_controls("@fret(1)\nexport component Main() { frame }");
    let sink = Arc::new(Sink::default());
    ui.tree.set_diagnostic_sink(Some(sink.clone()));
    let _ = ui
        .tree
        .dispatch(ui.root, InputEvent::WindowFocus(true), Default::default());
    let epoch = ui.next_native_frame_epoch();
    let mut text = TextLayoutCache::new();
    let clock = super::RedrawActions {
        services: (&mut ClipboardService::default()).into(),
        commands: &mut Vec::new(),
    }
    .admit(
        SURFACE,
        &mut ui,
        &mut app,
        &mut text,
        input,
        std::time::Instant::now(),
    )
    .unwrap();
    ui.finish_app_frame(SURFACE, input, clock, &mut text, &mut app)
        .unwrap();
    let batches = sink.0.lock().unwrap();
    assert_eq!(
        batches
            .iter()
            .map(|(epoch, stage, _)| (*epoch, *stage))
            .collect::<Vec<_>>(),
        [
            (epoch, FrameStage::InputArbitration),
            (epoch, FrameStage::Publication),
            (epoch, FrameStage::LayoutAndMotion),
            (epoch, FrameStage::ProjectionAndPresent),
        ]
    );
    assert!(matches!(
        batches[0].2.as_slice(),
        [FrameDiagnosticRecord::RoutingVerdict { .. }]
    ));
    assert!(matches!(
        batches[1].2.as_slice(),
        [FrameDiagnosticRecord::PublicationBatch {
            committed: true,
            ..
        }]
    ));
}

#[test]
fn a_post_publication_frame_write_requests_the_next_on_demand_frame() {
    let (mut ui, mut app, input) = mount_controls(
        r#"@fret(1)
export component Main() {
    state ready: Bool = false

    col {
        if ready { frame(key: "ready") }
    }
}"#,
    );
    let path = app.0.local_path(app.0.root_instance(), "ready").unwrap();
    let mut text = TextLayoutCache::new();
    let mut clipboard = ClipboardService::default();
    let mut actions = super::RedrawActions {
        services: (&mut clipboard).into(),
        commands: &mut Vec::new(),
    };
    for update in [true, false] {
        let clock = actions
            .admit(
                SURFACE,
                &mut ui,
                &mut app,
                &mut text,
                input,
                std::time::Instant::now(),
            )
            .unwrap();
        let revision = ui.store.value_revision();
        if update {
            assert!(ui.store.set(path, true.into()));
        }
        ui.request_publication_after(revision);
        let result = ui
            .finish_app_frame(SURFACE, input, clock, &mut text, &mut app)
            .unwrap();
        assert_eq!(ui.tree.find_by_key(ui.root, "ready").is_some(), !update);
        assert_eq!(
            redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result),
            update
        );
    }
}

#[test]
fn on_demand_redraw_keeps_toast_timers_running_until_expiration() {
    use super::control_timer_redraw;
    use fret_core::WakeDemand;
    use std::time::Duration;

    let source = r#"
        @fret(1)

        export component Main() {
            toast_viewport &toasts(key: "toasts") {
                frame(w: 100dp, h: 20dp) as part item {
                    text("") as part message
                }
            }
        }
        "#;
    let (mut ui, mut app, input) = mount_controls(source);
    let mut text = TextLayoutCache::new();
    let viewport = ui.tree.find_by_key(ui.root, "toasts").unwrap();
    let viewport = ui.controls.control(viewport).unwrap();
    let start = 8_000_000_000;
    let step = |ui: &mut HostedSurface, app: &mut MountedApp, text: &mut TextLayoutCache, now| {
        let mut input = input;
        input.delta_seconds = 0.001;
        let clock = super::RedrawActions {
            services: (&mut crate::session::ClipboardService::default()).into(),
            commands: &mut Vec::new(),
        }
        .admit(SURFACE, ui, app, text, input, now)
        .unwrap();
        ui.finish_app_frame(SURFACE, input, clock, text, app)
            .unwrap()
    };
    let epoch = ui.clock.instant_at(Duration::ZERO).unwrap();
    step(
        &mut ui,
        &mut app,
        &mut text,
        epoch + Duration::from_nanos(start),
    );
    let toast = fret_base::Toast::new("Saved", Some(Duration::from_millis(120)));
    assert!(
        ui.controls
            .push_toast(&mut ui.tree, viewport, toast)
            .is_some()
    );
    let deadline = start + 120_000_000;
    let due = epoch + Duration::from_nanos(deadline);
    let before = due - Duration::from_nanos(1);
    let (mut later, mut later_app, _) = mount_controls(source);
    later.clock = crate::driver_core::SurfaceClock::new(epoch + Duration::from_secs(1));
    step(
        &mut later,
        &mut later_app,
        &mut text,
        epoch + Duration::from_nanos(start),
    );
    let later_viewport = later.tree.find_by_key(later.root, "toasts").unwrap();
    let later_viewport = later.controls.control(later_viewport).unwrap();
    let later_timeout = Duration::from_millis(240);
    assert!(
        later
            .controls
            .push_toast(
                &mut later.tree,
                later_viewport,
                fret_base::Toast::new("Later", Some(later_timeout))
            )
            .is_some()
    );
    let _ = ui.tree.take_anim_frame_request();
    let result = step(&mut ui, &mut app, &mut text, before);
    assert!(!result.motion_busy);
    assert!(!redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
    assert_eq!(ui.controls.toast_presentations(viewport).count(), 1);
    assert_eq!(
        ui.wake_demand(deadline - 1).demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline
        },
    );
    assert_eq!(ui.next_deadline(before), Some(due));
    assert_eq!(control_timer_redraw([&ui], before), (false, Some(due)));
    assert_eq!(
        control_timer_redraw([&later, &ui], before),
        (false, Some(due))
    );
    assert_eq!(control_timer_redraw([&ui], due), (true, None));

    let result = step(&mut ui, &mut app, &mut text, due);
    assert!(!result.motion_busy);
    assert_eq!(ui.controls.toast_presentations(viewport).count(), 0);
    assert_eq!(ui.wake_demand(deadline).demand, WakeDemand::Parked);
    assert_eq!(control_timer_redraw([&ui], due), (false, None));
    assert_eq!(
        control_timer_redraw([&later, &ui], due),
        (
            false,
            Some(epoch + Duration::from_nanos(start) + later_timeout)
        )
    );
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
        let clock = super::RedrawActions {
            services: (&mut ClipboardService::default()).into(),
            commands: &mut Vec::new(),
        }
        .admit(
            SURFACE,
            &mut ui,
            &mut App,
            &mut text,
            input,
            std::time::Instant::now(),
        )
        .unwrap();
        let result = super::step_surface_frame(
            &mut extracted,
            SURFACE,
            &mut ui,
            &mut App,
            &mut text,
            (&mut input, clock),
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
                (crate::HostWindowId::PRIMARY, SURFACE),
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
                (crate::HostWindowId::PRIMARY, SURFACE),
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
    assert!(app.actions.is_empty());
    let _ = drain_actions(
        &mut app,
        &mut clipboard,
        (crate::HostWindowId::PRIMARY, SURFACE),
        &mut ui,
        None,
        &mut InputResponse::default(),
        &mut text,
    );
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
        r#"
        @fret(1)

        export component Main() {
            scroll_bar &area(w: 120dp, h: 100dp, visibility: .always, min_thumb_length: 48) {
                scroll_view(w: 120dp, h: 100dp, focusable: false) as part viewport {
                    frame(w: 120dp, h: 400dp)
                }
                frame(w: 7dp, h: 100dp) as part track {
                    frame(w: 7dp, bg: #ffffff) as part thumb
                }
            }
        }
        "#,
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
            (crate::HostWindowId::PRIMARY, SURFACE),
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
fn on_demand_resize_paints_settled_layout_bindings() {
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
        parse_blueprint(
            r#"@fret(1)
export component Main() {
    text &size($view.w < 150dp ? "narrow" : "wide", key: "size", w: 100vw)
}"#,
        )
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

    for (width, text_value) in [(100.0, "narrow"), (200.0, "wide")] {
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([width, 30.0]), 1.0, 0.0);
        let result = ui
            .step_with_app(SURFACE, input, &mut text, &mut app)
            .unwrap();
        assert!(!ui.tree.has_active_animations());
        assert!(result.repainted);
        assert_eq!(ui.tree.text_content(label).unwrap().as_str(), text_value);
        let result = ui
            .step_with_app(SURFACE, input, &mut text, &mut app)
            .unwrap();
        assert!(!redraw_after_frame(&mut ui, RedrawPolicy::OnDemand, result));
    }
}

#[test]
fn on_demand_resize_updates_a_pooled_tree_window_after_layout() {
    use fret_base::{RowKey, TreeRow};

    let (mut ui, mut app, _) = mount_controls(
        r#"@fret(1)
export component Main() {
    tree_view(key: "outline", w: 120px, h: 100vh, row_height: 20, row_template: "Entry", row_capacity: 32, row_overscan: 0) {
        scroll_view(w: 120px, h: 100vh, axis: .y) as part viewport {
            host_slot(key: "rows", w: 120px, h: .fit) as part content
        }
    }
}
export component Entry() {
    state row_key: RowKey = 0u64
    state label: String = ""
    row(w: 120px, h: 20px, item_key: row_key) as export part item: Skin<Paint> { text(label) }
}
"#,
    );
    let outline = ui.tree.find_by_key(ui.root, "outline").unwrap();
    let control = ui.controls.control(outline).unwrap();
    ui.controls
        .set_tree_view_rows_by_key(
            &mut ui.tree,
            &mut ui.store,
            control,
            (0..24).map(|index| TreeRow::new_typed(RowKey::Uint(index), format!("Entry {index}"))),
        )
        .unwrap();
    let root = ui.root;
    let mut text = TextLayoutCache::new();
    let input =
        |height| SurfaceFrameInput::new(root, ViewportMetrics::new([120.0, height]), 1.0, 0.0);
    let row = |ui: &HostedSurface, key| {
        ui.controls
            .tree_view(control)
            .unwrap()
            .row_node_by_key(&RowKey::Uint(key))
    };
    let mut step = |ui: &mut HostedSurface, height| {
        let result = ui
            .step_with_app(SURFACE, input(height), &mut text, &mut app)
            .unwrap();
        redraw_after_frame(ui, RedrawPolicy::OnDemand, result)
    };

    step(&mut ui, 40.0);
    assert!(!step(&mut ui, 40.0));
    let first = row(&ui, 0).unwrap();
    assert!(row(&ui, 4).is_none());
    assert!(step(&mut ui, 120.0));
    assert!(row(&ui, 4).is_none());
    assert!(!step(&mut ui, 120.0));
    assert_eq!(row(&ui, 0), Some(first));
    assert!(row(&ui, 4).is_some());
    assert!(!step(&mut ui, 120.0));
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
    @fret(1)

    export component PropertyRow() {
        row {
            text &label("Samples", key: "label")
            text_input &field(key: "field", value: "16")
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

#[cfg(feature = "backend-cpu")]
mod live {
    use super::{super::Driver, *};
    use crate::HostWindowId;
    use crate::session::{
        HostBackend, HostCommand, HostConfig, HostEvent, HostEventProxy, HostSession, NativeKey,
        docking::DockChromeAction,
    };
    use accesskit::{Action, ActionRequest};
    use dockspace::{Axis, DockLayout, DockNode, ItemId, TabKey};
    use fret_core::{
        ActionId, InputDeviceId, KeyCode, Modifiers, PointerButton, UiAction, UiScalePolicy,
        behaviors::KeepLifecycle,
    };
    use winit::application::ApplicationHandler;
    use winit::dpi::PhysicalPosition;
    use winit::event::{
        ButtonSource, ElementState, FingerId, MouseButton, PointerSource, WindowEvent,
    };
    use winit::event_loop::{ActiveEventLoop, EventLoop, run_on_demand::EventLoopExtRunOnDemand};
    use winit::keyboard::{Key, NamedKey};

    const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
    const SIBLING: SurfaceId = SurfaceId(2);
    const UTILITY: SurfaceId = SurfaceId(3);
    const CLICK: ActionId = ActionId(7);

    // A winit process permits only one event loop. Run the scenarios in separate sessions.
    #[cfg_attr(any(target_os = "linux", target_os = "windows"), test)]
    #[cfg_attr(
        any(target_os = "linux", target_os = "windows"),
        ignore = "requires a native desktop session"
    )]
    fn native_window_driver_regressions() {
        struct Suite(Option<HostEventProxy>);

        impl ApplicationHandler for Suite {
            fn can_create_surfaces(&mut self, events: &dyn ActiveEventLoop) {
                let Some(proxy) = self.0.take() else { return };
                #[cfg(target_os = "windows")]
                decorated_window_dock_bounds_start_inside_the_outer_frame(events);
                confined_scrub_delivers_only_the_captured_mouse_motion(events, &proxy);
                dropped_dock_frame_keeps_pointer_and_accessibility_routes(events, &proxy);
                dock_tab_activation_routes_keys_to_the_last_presented_pane(events, &proxy);
                docked_middle_drag_keeps_its_pane_through_an_interleaved_primary_click(
                    events, &proxy,
                );
                modal_sibling_retires_captured_touch_before_deferred_blur(events, &proxy);
                Driver::<()>::native_dock_escape(events, &proxy);
                Driver::<()>::native_drag_across_panes(events, &proxy);
                Driver::<()>::native_close_approval(events, &proxy);
                Driver::<()>::native_modal_blocks_background_close(events, &proxy);
                Driver::<()>::native_dock_ime(events, &proxy);
                Driver::<()>::native_popup_retry(events, &proxy);
                raw_release_split_by_redraw_preserves_window_release_and_cancels_when_lost(
                    events, &proxy,
                );
                events.exit();
            }

            fn window_event(
                &mut self,
                _: &dyn ActiveEventLoop,
                _: winit::window::WindowId,
                _: WindowEvent,
            ) {
            }
        }

        let mut builder = EventLoop::builder();
        #[cfg(target_os = "linux")]
        {
            use winit::platform::x11::EventLoopBuilderExtX11;
            builder.with_any_thread(true).with_x11();
        }
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::EventLoopBuilderExtWindows;
            builder.with_any_thread(true);
        }
        let mut events = builder.build().unwrap();
        let (proxy, _receiver) = HostEventProxy::channel(events.create_proxy());
        let mut suite = Suite(Some(proxy));
        events.run_app_on_demand(&mut suite).unwrap();
        assert!(suite.0.is_none());
    }

    // Compile the scenarios on macOS too. AppKit requires an event loop on the process main thread.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    const _: fn() = native_window_driver_regressions;

    #[cfg(target_os = "windows")]
    fn decorated_window_dock_bounds_start_inside_the_outer_frame(events: &dyn ActiveEventLoop) {
        use crate::session::docking::native_dock::{client_bounds, outer_bounds};
        use winit::{dpi::PhysicalSize, window::WindowAttributes};

        let window = events
            .create_window(
                WindowAttributes::default()
                    .with_visible(false)
                    .with_decorations(true)
                    .with_surface_size(PhysicalSize::new(320, 200)),
            )
            .unwrap();
        let client = client_bounds(window.as_ref()).unwrap();
        let outer = outer_bounds(window.as_ref()).unwrap();
        assert!(client.x() >= outer.x());
        assert!(
            client.y() > outer.y(),
            "the client origin must include the title bar"
        );
        let size = window.surface_size();
        assert_eq!(
            [client.width(), client.height()],
            [f64::from(size.width), f64::from(size.height)]
        );
    }

    impl<A: HostApp> Driver<A> {
        pub(in crate::session) fn native_test_session(root: HostedSurface) -> HostSession {
            HostSession::new(
                HostConfig {
                    backend: HostBackend::Cpu,
                    ..HostConfig::new("Fret native regression test", 800, 600)
                },
                root,
            )
        }

        pub(in crate::session) fn open_native_test_window(
            mut session: HostSession,
            app: A,
            events: &dyn ActiveEventLoop,
            proxy: &HostEventProxy,
        ) -> Self {
            session.proxy = Some(proxy.clone());
            let mut driver = Self::new(session, app);
            driver.can_create_surfaces(events);
            assert!(driver.session.fatal.is_none(), "{:?}", driver.session.fatal);
            driver
        }

        pub(in crate::session) fn native_test_event(
            &mut self,
            events: &dyn ActiveEventLoop,
            window: HostWindowId,
            event: WindowEvent,
        ) {
            let native = self.session.windows[&window].window.id();
            self.window_event(events, native, event);
        }

        pub(in crate::session) fn native_test_command(
            &mut self,
            events: &dyn ActiveEventLoop,
            command: HostCommand,
        ) {
            self.handle_host_event(events, HostEvent::Commands(vec![command]));
        }

        pub(in crate::session) fn native_test_move(
            &mut self,
            events: &dyn ActiveEventLoop,
            point: [f32; 2],
        ) {
            let [x, y] = self.session.windows[&PRIMARY]
                .input_mapping()
                .physical_point(point);
            self.native_test_event(
                events,
                PRIMARY,
                WindowEvent::PointerMoved {
                    device_id: None,
                    position: PhysicalPosition::new(f64::from(x), f64::from(y)),
                    primary: true,
                    source: PointerSource::Mouse,
                },
            );
            self.flush_mouse_motion(events);
        }

        pub(in crate::session) fn native_test_button(
            &mut self,
            events: &dyn ActiveEventLoop,
            state: ElementState,
        ) {
            self.native_test_mouse_button(events, MouseButton::Left, state);
        }

        fn native_test_mouse_button(
            &mut self,
            events: &dyn ActiveEventLoop,
            button: MouseButton,
            state: ElementState,
        ) {
            let position = self.session.windows[&PRIMARY].cursor.unwrap_or_default();
            self.native_test_event(
                events,
                PRIMARY,
                WindowEvent::PointerButton {
                    device_id: None,
                    state,
                    position,
                    primary: true,
                    button: ButtonSource::Mouse(button),
                    is_macos_activation_click: false,
                },
            );
        }

        pub(in crate::session) fn drop_native_dock_candidate(
            &mut self,
            events: &dyn ActiveEventLoop,
        ) -> Vec<SurfaceId> {
            let mut composed = None;
            let mut commands = Vec::new();
            self.redraw_dock(events, |host, app, display| {
                let dock = host.dock.as_mut().unwrap();
                super::super::compose_dock(
                    dock,
                    display,
                    host.windows.get_mut(&PRIMARY).unwrap(),
                    (&mut host.surfaces, app),
                    &mut host.text,
                    &mut super::super::RedrawActions {
                        services: (&mut host.clipboard).into(),
                        commands: &mut commands,
                    },
                    |_, _, _, _, _| Ok(Default::default()),
                )?;
                // Reject the completed composition at the renderer's presentation boundary.
                composed = Some(
                    display
                        .panes()
                        .iter()
                        .map(|pane| dock.surface(pane.item))
                        .collect(),
                );
                Ok(None)
            })
            .unwrap();
            self.commands(events, commands);
            composed.expect("the driver must compose a candidate before dropping it")
        }
    }

    #[derive(Default)]
    struct App {
        clicks: Vec<SurfaceId>,
        presses: Vec<(SurfaceId, [f32; 2])>,
        input: Vec<(SurfaceId, InputEvent)>,
        presentations: usize,
    }

    impl HostApp for App {
        fn intercept_input(
            &mut self,
            surface: SurfaceId,
            _: &mut HostedSurface,
            event: &InputEvent,
        ) -> bool {
            if let InputEvent::PointerDown { point, .. } = *event {
                self.presses.push((surface, point));
            }
            self.input.push((surface, event.clone()));
            false
        }

        fn unhandled_action(&mut self, surface: SurfaceId, action: UiAction) {
            if matches!(action, UiAction::Trigger { action: CLICK, .. }) {
                self.clicks.push(surface);
            }
        }

        fn dock_presented(&mut self, _: HostWindowId, _: &fret_dockspace::SolvedSurface) {
            self.presentations += 1;
        }

        fn on_error(&mut self, window: HostWindowId, error: &str) {
            panic!("{window:?}: {error}");
        }
    }

    fn button() -> HostedSurface {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
                style.width = Length::Percent(100.0);
                style.height = Length::Percent(100.0);
            }),
        );
        tree.set_click_action(root, Some(CLICK));
        HostedSurface::new(tree, Default::default(), Default::default(), root)
    }

    fn confined_scrub_delivers_only_the_captured_mouse_motion(
        events: &dyn ActiveEventLoop,
        proxy: &HostEventProxy,
    ) {
        use crate::session::{ContinuousGrabMode, CursorGrab, LockOwner};
        use fret_core::input::InputDeviceId;
        use winit::event::{DeviceEvent, DeviceId};

        let session = Driver::<App>::native_test_session(button());
        let mut driver = Driver::open_native_test_window(session, App::default(), events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        driver.native_test_move(events, [20.0, 20.0]);
        driver.native_test_button(events, ElementState::Pressed);
        let press = driver
            .session
            .drag
            .native
            .primary_press(InputDeviceId::DEFAULT)
            .unwrap();
        let window = driver.session.windows.get_mut(&PRIMARY).unwrap();
        let origin = window.cursor.unwrap();
        assert_eq!(
            window.continuous_grab.begin(
                Some(origin.into()),
                window.coordinates.pixels.map(f64::from),
                |mode| mode == CursorGrab::Confine,
                |_| false,
            ),
            ContinuousGrabMode::Confined
        );
        window.lock = LockOwner::FretWidget;
        window.scrub_press = Some(press.id);
        window.scrub_mapping = Some(window.input_mapping());
        driver.app.input.clear();

        driver.native_test_move(events, [28.0, 20.0]);
        driver.route_device_event(
            events,
            None,
            DeviceEvent::PointerMotion { delta: (8.0, 0.0) },
        );
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::PointerMoved {
                device_id: Some(DeviceId::from_raw(7)),
                position: PhysicalPosition::new(origin.x + 80.0, origin.y),
                primary: true,
                source: PointerSource::Mouse,
            },
        );
        driver.native_test_move(events, [28.0, 20.0]);
        driver.native_test_move(events, [24.0, 20.0]);
        let deltas: Vec<_> = driver
            .app
            .input
            .iter()
            .filter_map(|(_, event)| {
                if let InputEvent::PointerMove { delta, .. } = event {
                    Some(*delta)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(deltas, [[8.0, 0.0], [-4.0, 0.0]]);
        assert_eq!(driver.session.windows[&PRIMARY].scrub_press, Some(press.id));
        driver.native_test_button(events, ElementState::Released);
    }

    fn raw_release_split_by_redraw_preserves_window_release_and_cancels_when_lost(
        events: &dyn ActiveEventLoop,
        proxy: &HostEventProxy,
    ) {
        use winit::event::{DeviceEvent, DeviceId};
        use winit::event_loop::ControlFlow;

        const RAW_RELEASE_UI: &str = r#"@fret(1)
extern selected: String?
export component Main() {
    state clicks: Int = 0

    row(w: 400dp, h: 300dp, gap: 16dp, pad: 12dp) {
        select(key: "quality", w: 160dp, value <=> selected) {
            button(key: "trigger", a11y_label: "Quality", w: 160dp, h: 32dp) as part trigger
            col(key: "popup") as part content {
                text("Balanced", key: "balanced", item_key: "balanced", h: 24dp) as part option
                text("High", key: "high", item_key: "high", h: 24dp) as part option
            }
        }
        button(key: "outside_plus", a11y_label: "+", w: 80dp, h: 32dp) {
            on click => set clicks = clicks + 1
        }
        text(f"{clicks}", key: "clicks_label", w: 40dp, h: 32dp)
    }
}
"#;
        let program = fret_data::parse_blueprint(RAW_RELEASE_UI).unwrap();
        let mut tree = UiTree::new();
        let mut store = fret_data::DataStore::new();
        let selected = store.path("selected");
        assert!(store.set(selected, fret_data::UiValue::Str("balanced".into())));
        let mut controls = fret_base::BaseRuntime::default();
        let mount = controls
            .mount(&mut tree, &mut store, program, "Main", Default::default())
            .unwrap();
        let root = mount.root();
        let ui = HostedSurface::new(tree, store, controls, root);

        struct RawReleaseApp(fret_data::patch::MountedBlueprint);
        impl HostApp for RawReleaseApp {
            fn frame_mounts(
                &mut self,
                _: SurfaceId,
            ) -> impl Iterator<Item = &mut fret_data::patch::MountedBlueprint> {
                std::iter::once(&mut self.0)
            }
        }

        let mut driver = Driver::open_native_test_window(
            Driver::<RawReleaseApp>::native_test_session(ui),
            RawReleaseApp(mount),
            events,
            proxy,
        );
        driver.native_test_event(events, PRIMARY, WindowEvent::Focused(true));
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);

        let center_of = |driver: &Driver<RawReleaseApp>, key: &str| {
            let ui = &driver.session.surfaces[&SurfaceId::ROOT].0;
            let node = ui.tree.find_by_key(ui.root, key).unwrap();
            let rect = ui.tree.visual_bounds(node).unwrap();
            [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
        };

        // 1. Open the Quality select dropdown.
        let trigger_pos = center_of(&driver, "trigger");
        driver.native_test_move(events, trigger_pos);
        driver.native_test_button(events, ElementState::Pressed);
        driver.native_test_button(events, ElementState::Released);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert_eq!(
            driver.session.surfaces[&SurfaceId::ROOT]
                .0
                .tree
                .layers()
                .paint_order()
                .count(),
            1,
            "Select dropdown must be open"
        );

        // 2. Click outside `+`, splitting WM_INPUT (DeviceEvent::Button Released) and
        //    WM_LBUTTONUP (WindowEvent::PointerButton Released) across RedrawRequested + about_to_wait!
        let plus_pos = center_of(&driver, "outside_plus");
        driver.native_test_move(events, plus_pos);
        driver.native_test_button(events, ElementState::Pressed);
        let raw_button = if cfg!(target_os = "linux") { 1 } else { 0 };
        driver.route_device_event(
            events,
            Some(DeviceId::from_raw(42)),
            DeviceEvent::Button {
                button: raw_button,
                state: ElementState::Released,
            },
        );
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        driver.about_to_wait(events);

        // Redraw interruption must request one immediate Poll pass instead of cancelling the press!
        assert_eq!(events.control_flow(), ControlFlow::Poll);
        assert!(
            driver
                .session
                .drag
                .native
                .primary_press(InputDeviceId::DEFAULT)
                .is_some(),
            "in-window primary press must survive RedrawRequested + about_to_wait"
        );

        // Next pump delivers WM_LBUTTONUP -> Select closes cleanly (first outside click swallowed)!
        driver.native_test_button(events, ElementState::Released);
        driver.about_to_wait(events);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);

        assert!(driver.pending_raw_releases.is_empty());
        let ui = &driver.session.surfaces[&SurfaceId::ROOT].0;
        let label = ui.tree.find_by_key(ui.root, "clicks_label").unwrap();
        assert!(matches!(
            ui.tree.kind(label),
            Some(NodeKind::Text(text)) if text.as_str() == "0"
        ));
        assert_eq!(
            ui.tree.layers().paint_order().count(),
            0,
            "Select dropdown must close once WM_LBUTTONUP arrives"
        );

        // 2b. Second click on `+` (even split by WM_INPUT + RedrawRequested) activates the button!
        driver.native_test_button(events, ElementState::Pressed);
        driver.route_device_event(
            events,
            Some(DeviceId::from_raw(42)),
            DeviceEvent::Button {
                button: raw_button,
                state: ElementState::Released,
            },
        );
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        driver.about_to_wait(events);
        assert_eq!(events.control_flow(), ControlFlow::Poll);
        driver.native_test_button(events, ElementState::Released);
        driver.about_to_wait(events);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert!(driver.pending_raw_releases.is_empty());
        let ui = &driver.session.surfaces[&SurfaceId::ROOT].0;
        let label = ui.tree.find_by_key(ui.root, "clicks_label").unwrap();
        assert!(matches!(
            ui.tree.kind(label),
            Some(NodeKind::Text(text)) if text.as_str() == "1"
        ));

        // 3. Fast flick outside window: WM_INPUT arrives BEFORE PointerLeft (no WM_LBUTTONUP ever comes).
        //    Once PointerLeft sets cursor_outside, about_to_wait immediately reconciles and cancels (0 leak).
        driver.native_test_move(events, plus_pos);
        driver.native_test_button(events, ElementState::Pressed);
        driver.route_device_event(
            events,
            Some(DeviceId::from_raw(42)),
            DeviceEvent::Button {
                button: raw_button,
                state: ElementState::Released,
            },
        );
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        driver.about_to_wait(events);
        assert!(
            driver
                .session
                .drag
                .native
                .primary_press(InputDeviceId::DEFAULT)
                .is_some()
        );
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::PointerLeft {
                device_id: None,
                position: None,
                primary: true,
                kind: PointerSource::Mouse.into(),
            },
        );
        driver.about_to_wait(events);
        assert!(
            driver
                .session
                .drag
                .native
                .primary_press(InputDeviceId::DEFAULT)
                .is_none(),
            "raw release must not leak once the cursor leaves the window"
        );
        assert!(driver.pending_raw_releases.is_empty());

        // 4. Even if neither WM_LBUTTONUP nor PointerLeft ever arrives, the bounded grace deadline cancels.
        driver.native_test_move(events, plus_pos);
        driver.native_test_button(events, ElementState::Pressed);
        driver.route_device_event(
            events,
            Some(DeviceId::from_raw(42)),
            DeviceEvent::Button {
                button: raw_button,
                state: ElementState::Released,
            },
        );
        driver.about_to_wait(events);
        assert_eq!(driver.pending_raw_releases.len(), 1);
        driver.pending_raw_releases[0].observed_at -= std::time::Duration::from_millis(32);
        driver.about_to_wait(events);
        assert!(
            driver
                .session
                .drag
                .native
                .primary_press(InputDeviceId::DEFAULT)
                .is_none(),
            "raw release must reconcile after bounded grace window even without PointerLeft"
        );
        assert!(driver.pending_raw_releases.is_empty());
    }

    fn modal_sibling_retires_captured_touch_before_deferred_blur(
        events: &dyn ActiveEventLoop,
        proxy: &HostEventProxy,
    ) {
        use fret_core::behaviors::{Layer, LayerKind};

        let mut session = Driver::<App>::native_test_session(button());
        assert!(session.add_tab(SIBLING, button(), KeepLifecycle::Keep));
        let layout = DockNode::equal_split(
            Axis::Horizontal,
            [SURFACE, SIBLING].map(|surface| DockNode::pane(ItemId::new(surface.0))),
        )
        .unwrap();
        session.set_dockspace(DockLayout::single(layout)).unwrap();
        let mut driver = Driver::open_native_test_window(session, App::default(), events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        driver.native_test_event(events, PRIMARY, WindowEvent::Focused(true));

        let pane_point = |surface| {
            let pane = driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .placement(surface)
                .unwrap();
            let [x, y] = driver.session.windows[&PRIMARY]
                .input_mapping()
                .physical_point([pane.layout_bounds.x + 20.0, pane.layout_bounds.y + 20.0]);
            PhysicalPosition::new(f64::from(x), f64::from(y))
        };
        let [origin, sibling] = [SURFACE, SIBLING].map(pane_point);
        let touch = |state, position| WindowEvent::PointerButton {
            device_id: None,
            state,
            position,
            primary: true,
            button: ButtonSource::Touch {
                finger_id: FingerId::from_raw(7),
                force: None,
            },
            is_macos_activation_click: false,
        };
        let device = driver.session.drag.native.device(None);
        driver.native_test_event(events, PRIMARY, touch(ElementState::Pressed, origin));
        let ui = &driver.session.surfaces[&SURFACE].0;
        let &[pointer] = ui.active_touches.as_slice() else {
            panic!("expected one active native touch");
        };
        assert!(matches!(pointer, PointerId::Touch(_)));
        assert!(
            ui.tree
                .pointer_capture_for_device(device, pointer)
                .is_some()
        );
        assert!(ui.tree.window_has_focus(ui.root));

        driver.change_dock_focus(events, Some(SIBLING));
        let ui = &driver.session.surfaces[&SURFACE].0;
        assert!(
            ui.tree.window_has_focus(ui.root),
            "blur should wait for touch end"
        );
        let ui = &mut driver.session.surfaces.get_mut(&SIBLING).unwrap().0;
        let panel = ui.tree.spawn(NodeKind::Box, NodeStyle::default());
        ui.tree
            .open_layer(ui.root, Layer::new(panel, LayerKind::Modal))
            .unwrap();

        driver.app.input.clear();
        driver.native_test_event(events, PRIMARY, touch(ElementState::Released, sibling));
        assert!(matches!(driver.app.input.as_slice(), [
            (SURFACE, InputEvent::PointerCancel { id }),
            (SURFACE, InputEvent::WindowFocus(false)),
        ] if *id == pointer));
        let ui = &driver.session.surfaces[&SURFACE].0;
        assert!(ui.active_touches.is_empty());
        assert!(
            ui.tree
                .pointer_capture_for_device(device, pointer)
                .is_none()
        );
        assert!(!ui.tree.window_has_focus(ui.root));
        assert!(
            driver.session.surfaces[&SIBLING]
                .0
                .active_touches
                .is_empty()
        );
        assert!(
            !driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .captures
                .contains_key(&(device, pointer))
        );
        assert!(driver.app.clicks.is_empty());
    }

    fn access_event(
        driver: &mut Driver<App>,
        events: &dyn ActiveEventLoop,
        event: accesskit_xplat::WindowEvent,
    ) {
        driver.handle_host_event(
            events,
            HostEvent::Accessibility {
                window_id: driver.session.windows[&PRIMARY].window.id(),
                event,
            },
        );
    }

    fn access_request(driver: &Driver<App>, surface: SurfaceId, action: Action) -> ActionRequest {
        let ui = &driver.session.surfaces[&surface].0;
        let bridge = &driver.session.dock.as_ref().unwrap().a11y.panes[&surface].bridge;
        ActionRequest {
            action,
            target_tree: ui.tree_id,
            target_node: bridge.published_id(ui.root).unwrap(),
            data: None,
        }
    }

    fn access_chrome(
        driver: &mut Driver<App>,
        events: &dyn ActiveEventLoop,
        action: DockChromeAction,
    ) {
        let target_node = driver
            .session
            .dock
            .as_ref()
            .unwrap()
            .a11y
            .published_chrome_node(action)
            .expect("published dock action");
        access_event(
            driver,
            events,
            accesskit_xplat::WindowEvent::ActionRequested(ActionRequest {
                action: Action::Click,
                target_tree: accesskit::TreeId::ROOT,
                target_node,
                data: None,
            }),
        );
    }

    fn press_native_key(
        driver: &mut Driver<App>,
        events: &dyn ActiveEventLoop,
        key: Key,
        modifiers: Modifiers,
    ) {
        driver.route_key(
            events,
            PRIMARY,
            NativeKey {
                key: &key,
                key_without_modifiers: None,
                physical_key: None,
                state: ElementState::Pressed,
                repeat: false,
                text: None,
                modifiers,
                right_alt: false,
                is_synthetic: false,
            },
        );
    }

    fn dropped_dock_frame_keeps_pointer_and_accessibility_routes(
        events: &dyn ActiveEventLoop,
        proxy: &HostEventProxy,
    ) {
        use accesskit_xplat::WindowEvent::{ActionRequested, InitialTreeRequested};

        let mut session = Driver::<App>::native_test_session(button());
        session.config.ui_scale_policy = UiScalePolicy::ContainAspect {
            reference: [640.0, 360.0],
        };
        assert!(session.add_tab(SIBLING, button(), KeepLifecycle::Keep));
        assert!(session.add_tab(UTILITY, button(), KeepLifecycle::Keep));
        let [document, sibling, utility] =
            [SURFACE, SIBLING, UTILITY].map(|surface| ItemId::new(surface.0));
        session
            .set_dockspace(DockLayout::single(
                DockNode::equal_split(
                    Axis::Horizontal,
                    [DockNode::tabs([document, sibling]), DockNode::pane(utility)],
                )
                .unwrap(),
            ))
            .unwrap();
        let mut driver = Driver::open_native_test_window(session, App::default(), events, proxy);
        access_event(&mut driver, events, InitialTreeRequested);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert_eq!(driver.app.presentations, 1);

        let dock = driver.session.dock.as_ref().unwrap();
        let pane = dock.placement(SURFACE).unwrap();
        let tabs_node = dock
            .presented
            .as_ref()
            .unwrap()
            .surface
            .layout()
            .all_tabs()
            .next()
            .unwrap()
            .node;
        let point = [pane.layout_bounds.x + 20.0, pane.layout_bounds.y + 20.0];
        let mapping = driver.session.windows[&PRIMARY].input_mapping();
        assert!(mapping.physical_content_rect().y > 0.0);
        let old_click = access_request(&driver, SURFACE, Action::Click);
        let old_focus = access_request(&driver, SURFACE, Action::Focus);
        let utility_click = access_request(&driver, UTILITY, Action::Click);
        let utility_focus = access_request(&driver, UTILITY, Action::Focus);
        let unpublished_sibling_click = ActionRequest {
            target_tree: driver.session.surfaces[&SIBLING].0.tree_id,
            ..old_click.clone()
        };

        driver.native_test_command(events, HostCommand::Show(SIBLING));
        driver.native_test_command(
            events,
            HostCommand::Zoom {
                window: PRIMARY,
                factor: 0.75,
            },
        );
        assert_eq!(
            driver.drop_native_dock_candidate(events),
            [SIBLING, UTILITY]
        );
        assert_eq!(driver.app.presentations, 1);
        assert_eq!(driver.session.windows[&PRIMARY].input_mapping(), mapping);
        access_chrome(
            &mut driver,
            events,
            DockChromeAction::ActivateTab {
                tabs_node,
                key: TabKey::Item(document),
            },
        );
        assert_eq!(
            driver.session.dock.as_ref().unwrap().pending_focus,
            Some(sibling)
        );
        let [x, y] = mapping.physical_point(point);
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::PointerMoved {
                device_id: None,
                position: PhysicalPosition::new(f64::from(x), f64::from(y)),
                primary: true,
                source: PointerSource::Mouse,
            },
        );
        driver.native_test_button(events, ElementState::Pressed);
        driver.native_test_button(events, ElementState::Released);
        let [(surface, [x, y])] = driver.app.presses.as_slice() else {
            panic!("expected a single pane press: {:?}", driver.app.presses);
        };
        assert_eq!(*surface, SURFACE);
        assert!(
            (x - 20.0).abs() < 0.001 && (y - 20.0).abs() < 0.001,
            "{x}, {y}"
        );
        assert_eq!(driver.app.clicks, [SURFACE]);

        access_event(&mut driver, events, ActionRequested(old_click.clone()));
        access_event(&mut driver, events, ActionRequested(utility_click));
        access_event(
            &mut driver,
            events,
            ActionRequested(unpublished_sibling_click),
        );
        assert_eq!(driver.app.clicks, [SURFACE, SURFACE, UTILITY]);

        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        assert_eq!(driver.app.presentations, 2);
        assert_ne!(driver.session.windows[&PRIMARY].input_mapping(), mapping);
        let sibling_click = access_request(&driver, SIBLING, Action::Click);
        let sibling_focus = access_request(&driver, SIBLING, Action::Focus);
        access_event(&mut driver, events, ActionRequested(sibling_click));
        access_event(&mut driver, events, ActionRequested(utility_focus));
        assert_eq!(driver.session.windows[&PRIMARY].active, Some(UTILITY));
        access_event(&mut driver, events, ActionRequested(old_focus));
        access_event(&mut driver, events, ActionRequested(old_click));
        assert_eq!(driver.session.windows[&PRIMARY].active, Some(UTILITY));
        assert_eq!(driver.app.clicks, [SURFACE, SURFACE, UTILITY, SIBLING]);
        access_event(&mut driver, events, ActionRequested(sibling_focus));
        assert_eq!(driver.session.windows[&PRIMARY].active, Some(SIBLING));
    }

    fn dock_tab_activation_routes_keys_to_the_last_presented_pane(
        events: &dyn ActiveEventLoop,
        proxy: &HostEventProxy,
    ) {
        #[derive(Clone, Copy, Debug)]
        enum Activation {
            Accessibility,
            Overflow,
            CtrlTab,
        }

        for activation in [
            Activation::Accessibility,
            Activation::Overflow,
            Activation::CtrlTab,
        ] {
            let mut session = Driver::<App>::native_test_session(button());
            assert!(session.add_tab(SIBLING, button(), KeepLifecycle::Keep));
            let [visible, hidden] = [SURFACE, SIBLING].map(|surface| ItemId::new(surface.0));
            session
                .set_dockspace(DockLayout::single(DockNode::tabs([visible, hidden])))
                .unwrap();
            let dock = session.dock.as_mut().unwrap();
            dock.chrome.strip_config.min_tab_width = 600.0;
            dock.chrome.strip_config.max_tab_width = 600.0;
            let mut driver =
                Driver::open_native_test_window(session, App::default(), events, proxy);
            access_event(
                &mut driver,
                events,
                accesskit_xplat::WindowEvent::InitialTreeRequested,
            );
            driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
            driver.native_test_event(events, PRIMARY, WindowEvent::Focused(true));
            let dock = driver.session.dock.as_ref().unwrap();
            assert!(dock.placement(SURFACE).is_some());
            assert!(dock.placement(SIBLING).is_none());
            let tabs_node = dock
                .presented
                .as_ref()
                .unwrap()
                .surface
                .layout()
                .all_tabs()
                .next()
                .unwrap()
                .node;
            match activation {
                Activation::Accessibility => access_chrome(
                    &mut driver,
                    events,
                    DockChromeAction::ActivateTab {
                        tabs_node,
                        key: TabKey::Item(hidden),
                    },
                ),
                Activation::Overflow => {
                    access_chrome(
                        &mut driver,
                        events,
                        DockChromeAction::ToggleOverflow { tabs_node },
                    );
                    driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
                    press_native_key(
                        &mut driver,
                        events,
                        Key::Named(NamedKey::ArrowDown),
                        Modifiers::default(),
                    );
                    press_native_key(
                        &mut driver,
                        events,
                        Key::Named(NamedKey::Enter),
                        Modifiers::default(),
                    );
                }
                Activation::CtrlTab => press_native_key(
                    &mut driver,
                    events,
                    Key::Named(NamedKey::Tab),
                    Modifiers {
                        ctrl: true,
                        ..Default::default()
                    },
                ),
            }
            assert_eq!(
                driver.session.dock.as_ref().unwrap().pending_focus,
                Some(hidden),
                "{activation:?}"
            );
            let check_key = |driver: &mut Driver<App>, expected| {
                assert_eq!(
                    driver.session.windows[&PRIMARY].active,
                    Some(expected),
                    "{activation:?}"
                );
                driver.app.input.clear();
                press_native_key(
                    driver,
                    events,
                    Key::Character("x".into()),
                    Modifiers::default(),
                );
                assert!(
                    matches!(driver.app.input.as_slice(), [(surface, InputEvent::KeyDown { stroke, .. })]
                    if *surface == expected && matches!(&stroke.key, KeyCode::Character(text) if text == "x")),
                    "{activation:?}: {:?}",
                    driver.app.input
                );
            };
            check_key(&mut driver, SURFACE);
            assert_eq!(driver.drop_native_dock_candidate(events), [SIBLING]);
            check_key(&mut driver, SURFACE);
            driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
            check_key(&mut driver, SIBLING);
        }
    }

    fn docked_middle_drag_keeps_its_pane_through_an_interleaved_primary_click(
        events: &dyn ActiveEventLoop,
        proxy: &HostEventProxy,
    ) {
        let mut session = Driver::<App>::native_test_session(button());
        assert!(session.add_tab(SIBLING, button(), KeepLifecycle::Keep));
        let layout = DockNode::equal_split(
            Axis::Horizontal,
            [SURFACE, SIBLING].map(|surface| DockNode::pane(ItemId::new(surface.0))),
        )
        .unwrap();
        session.set_dockspace(DockLayout::single(layout)).unwrap();
        let mut driver = Driver::open_native_test_window(session, App::default(), events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let dock = driver.session.dock.as_ref().unwrap();
        let [origin, adjacent] =
            [SURFACE, SIBLING].map(|surface| dock.placement(surface).unwrap().layout_bounds);
        let start = [origin.x + 20.0, origin.y + 20.0];
        let splitter = [(origin.x + origin.width).midpoint(adjacent.x), start[1]];
        let end = [adjacent.x + 20.0, adjacent.y + 20.0];
        let contact = (InputDeviceId::DEFAULT, PointerId::Mouse);

        driver.native_test_move(events, start);
        driver.native_test_mouse_button(events, MouseButton::Middle, ElementState::Pressed);
        driver.native_test_move(events, splitter);
        driver.native_test_button(events, ElementState::Pressed);
        driver.native_test_button(events, ElementState::Released);
        let capture = &driver.session.dock.as_ref().unwrap().captures[&contact];
        assert_eq!(capture.pane.placement.item, ItemId::new(SURFACE.0));
        assert!(capture.owns(PointerButton::Middle));
        assert!(!capture.owns(PointerButton::Primary));

        driver.app.input.clear();
        driver.native_test_move(events, end);
        driver.native_test_mouse_button(events, MouseButton::Middle, ElementState::Released);
        assert!(
            matches!(
                driver.app.input.as_slice(),
                [(SURFACE, InputEvent::PointerMove { .. }), (SURFACE, InputEvent::PointerUp {
                    button: PointerButton::Middle, point, ..
                })] if point[0] > origin.width
            ),
            "{:?}",
            driver.app.input
        );
        assert!(
            !driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .captures
                .contains_key(&contact)
        );
        driver.app.input.clear();
        driver.native_test_move(events, [end[0] + 1.0, end[1]]);
        assert!(driver.app.input.iter().any(|(surface, event)| {
            *surface == SIBLING && matches!(event, InputEvent::PointerMove { .. })
        }));
    }
}

mod dock_routing {
    use super::*;
    use crate::session::{
        HostSession, SurfaceCoordinates,
        docking::{DockA11yChrome, DockChromeAction},
    };
    use accesskit::{Action, ActionRequest};
    use dockspace::{Axis, DockLayout, DockNode, ItemId, TabKey};
    use fret_core::{ActionId, InputDeviceId, PointerButton, behaviors::KeepLifecycle};

    const SIBLING: SurfaceId = SurfaceId(2);

    fn session(layout: DockNode) -> HostSession {
        let button = || {
            let mut tree = UiTree::new();
            let root = tree.spawn(
                NodeKind::Box,
                NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
            );
            tree.set_click_action(root, Some(ActionId(7)));
            HostedSurface::new(tree, Default::default(), Default::default(), root)
        };
        let mut host = HostSession::new_with_fonts(
            Default::default(),
            button(),
            crate::FontPolicy::BundledOnly,
        );
        assert!(host.add_tab(SIBLING, button(), KeepLifecycle::Keep));
        host.set_dockspace(DockLayout::single(layout)).unwrap();
        host
    }

    fn publish_accessibility(host: &mut HostSession, focused: SurfaceId) {
        let dock = host.dock.as_mut().unwrap();
        let frame = dock.presented.as_ref().unwrap();
        let panes: Vec<_> = frame
            .surface
            .panes()
            .iter()
            .map(|&pane| (dock.surface(pane.item), pane))
            .collect();
        dock.a11y.publish_with_chrome(
            (
                &panes,
                Some(DockA11yChrome {
                    surface: &frame.surface,
                    dock: &dock.dock,
                    bindings: &dock.bindings,
                }),
            ),
            Some(focused),
            frame.mapping,
            (&mut host.surfaces, &mut host.text, &mut ()),
            std::time::Instant::now(),
            |_| {},
        );
    }

    #[test]
    fn dropped_candidate_preserves_published_pane_routes_and_defers_focus() {
        let [visible, hidden] = [SURFACE, SIBLING].map(|surface| ItemId::new(surface.0));
        let mut host = session(DockNode::tabs([visible, hidden]));
        let [old_tree, new_tree] =
            [SURFACE, SIBLING].map(|surface| host.surfaces[&surface].0.tree_id);
        let mapping = SurfaceCoordinates::new([800, 600], 1.0, 1.0).mapping();
        let dock = host.dock.as_mut().unwrap();
        let first = dock
            .prepare(&(), &mut host.text, mapping.logical_size(), 1.0)
            .unwrap();
        let tabs_node = first.layout().all_tabs().next().unwrap().node;
        dock.commit_presentation(first, mapping);
        dock.a11y.set_active(true);
        publish_accessibility(&mut host, SURFACE);

        let dock = host.dock.as_mut().unwrap();
        let action = DockChromeAction::ActivateTab {
            tabs_node,
            key: TabKey::Item(hidden),
        };
        let chrome_node = dock.a11y.published_chrome_node(action).unwrap();
        assert_eq!(dock.published_chrome_action(chrome_node), Some(action));
        assert_eq!(dock.published_pane(old_tree, &host.surfaces), Some(SURFACE));

        dock.show(SIBLING).unwrap();
        let candidate = dock
            .prepare(&(), &mut host.text, mapping.logical_size(), 1.0)
            .unwrap();
        assert!(candidate.placement(hidden).is_some());
        assert!(candidate.placement(visible).is_none());
        assert_eq!(dock.pending_focus, Some(hidden));
        assert_eq!(dock.presented_focus_request(), None);
        assert_eq!(dock.published_chrome_action(chrome_node), None);
        assert_eq!(dock.published_pane(old_tree, &host.surfaces), Some(SURFACE));
        assert_eq!(dock.published_pane(new_tree, &host.surfaces), None);

        let (ui, _) = host.surfaces.get_mut(&SURFACE).unwrap();
        let bridge = &dock.a11y.panes[&SURFACE].bridge;
        let request = ActionRequest {
            action: Action::Click,
            target_tree: old_tree,
            target_node: bridge.published_id(ui.root).unwrap(),
            data: None,
        };
        assert!(ui.accessibility_action(SURFACE, &mut (), bridge, request));

        let next = dock
            .prepare(&(), &mut host.text, mapping.logical_size(), 1.0)
            .unwrap();
        dock.commit_presentation(next, mapping);
        assert_eq!(dock.presented_focus_request(), Some(SIBLING));
        assert_eq!(dock.published_pane(old_tree, &host.surfaces), None);
        assert_eq!(dock.published_pane(new_tree, &host.surfaces), None);
        publish_accessibility(&mut host, SIBLING);
        let dock = host.dock.as_ref().unwrap();
        assert_eq!(dock.published_pane(new_tree, &host.surfaces), Some(SIBLING));
    }

    #[test]
    fn middle_pane_capture_survives_primary_and_other_device_releases() {
        let [origin, adjacent] = [SURFACE, SIBLING].map(|surface| ItemId::new(surface.0));
        let mut host = session(
            DockNode::equal_split(Axis::Horizontal, [origin, adjacent].map(DockNode::pane))
                .unwrap(),
        );
        let mapping = SurfaceCoordinates::new([800, 600], 1.0, 1.0).mapping();
        let dock = host.dock.as_mut().unwrap();
        let frame = dock
            .prepare(&(), &mut host.text, mapping.logical_size(), 1.0)
            .unwrap();
        let placement = frame.placement(origin).unwrap();
        let adjacent_bounds = frame.placement(adjacent).unwrap().layout_bounds;
        dock.commit_presentation(frame, mapping);
        let contact = (InputDeviceId(1), PointerId::Mouse);
        let other_device = (InputDeviceId(2), PointerId::Mouse);
        let primary = Some(PointerButton::Primary);
        let middle = Some(PointerButton::Middle);

        dock.update_pane_capture(contact, origin, [20.0, 20.0], middle);
        assert!(dock.release_pane_capture(contact, primary).is_none());
        assert!(dock.release_pane_capture(other_device, middle).is_none());

        let point = [adjacent_bounds.x + 20.0, adjacent_bounds.y + 20.0];
        assert_eq!(dock.mouse_pane_hit(point).unwrap().0, SIBLING);
        let local = placement.captured_point(point);
        dock.update_pane_capture(contact, origin, local, primary);
        let primary_capture = dock.release_pane_capture(contact, primary).unwrap();
        assert_eq!(primary_capture.placement, placement);
        assert!(dock.captures[&contact].owns(PointerButton::Middle));
        let middle_capture = dock.release_pane_capture(contact, middle).unwrap();
        assert_eq!(middle_capture.placement, placement);
        assert_eq!(middle_capture.local, local);
        assert!(!dock.captures.contains_key(&contact));
    }
}

#[test]
fn workspace_restore_rebinds_panes_and_keeps_the_default_layout_on_legacy_json() {
    use crate::session::{HostConfig, HostSession};
    use dockspace::{DockLayout, DockNode, ItemId, ItemKeyMap};
    use fret_core::behaviors::KeepLifecycle;

    struct App;
    impl HostApp for App {}

    fn surface() -> HostedSurface {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        HostedSurface::new(tree, Default::default(), Default::default(), root)
    }

    let session = || {
        HostSession::new_with_fonts(
            HostConfig::default(),
            surface(),
            crate::FontPolicy::BundledOnly,
        )
    };
    let [old_preview, preview] = [SurfaceId(2), SurfaceId(42)];
    let mut original = session();
    assert!(original.add_tab(old_preview, surface(), KeepLifecycle::Keep));
    let document = || {
        let mut keys = ItemKeyMap::new();
        let editor_item = keys.ensure_item("editor");
        let preview_item = keys.ensure_item("preview");
        let tabs = DockNode::tabs([editor_item, preview_item]).with_selected(1);
        let layout = DockLayout::single(tabs);
        (keys, layout, editor_item, preview_item)
    };
    let (keys, layout, editor_item, preview_item) = document();
    assert_eq!(preview_item.get(), old_preview.0);
    assert!(
        original
            .set_dockspace_document(layout, keys, [(editor_item, SURFACE)])
            .is_err()
    );
    let (keys, layout, editor_item, preview_item) = document();
    original
        .set_dockspace_document(
            layout,
            keys,
            [(editor_item, SURFACE), (preview_item, old_preview)],
        )
        .unwrap();
    let saved = original.snapshot_workspace().unwrap();

    let mut restored = session();
    assert!(restored.add_tab(old_preview, surface(), KeepLifecycle::Keep));
    assert!(restored.add_tab(preview, surface(), KeepLifecycle::Keep));
    restored
        .set_dockspace(DockLayout::single(DockNode::pane(ItemId::new(SURFACE.0))))
        .unwrap();
    let lookup = |key: &str| match key {
        "editor" => Some(SURFACE),
        "preview" => Some(preview),
        _ => None,
    };
    for version in [1, 2] {
        let old = serde_json::json!({
            "schema_version": version,
            "windows": [{
                "mode": "windowed",
                "size": [800, 600],
                "active": "preview",
                "layout": {"kind": "tabs", "panels": ["editor", "preview"], "active": "preview"},
            }],
        });
        assert!(
            restored
                .restore_dockspace_document(old.to_string().as_bytes(), lookup)
                .is_err()
        );
        assert_eq!(restored.dock.as_ref().unwrap().open_surfaces(), [SURFACE]);
    }
    restored.restore_dockspace_document(&saved, lookup).unwrap();

    let dock = restored.dock.as_mut().unwrap();
    let solved = dock
        .prepare(&App, &mut restored.text, [800.0, 600.0], 1.0)
        .unwrap();
    let mapping = crate::session::SurfaceCoordinates::new([800, 600], 1.0, 1.0).mapping();
    dock.commit_presentation(solved, mapping);
    assert_eq!(dock.open_surfaces(), [SURFACE, preview]);
    assert!(dock.placement(preview).is_some());
    assert!(dock.placement(old_preview).is_none());
    assert!(dock.placement(SURFACE).is_none());
    assert!(restored.window_for_surface(old_preview).is_none());
}

#[derive(Default)]
struct Consumer {
    tree: Option<accesskit_consumer::Tree>,
    offers: usize,
    updates: usize,
    sampled_at: Option<std::time::Instant>,
}

impl Consumer {
    fn publish(
        &mut self,
        bridge: &mut crate::a11y::Accessibility,
        ui: Option<&mut HostedSurface>,
        coordinates: crate::session::SurfaceCoordinates,
        text: &mut TextLayoutCache,
    ) {
        self.publish_at(bridge, ui, coordinates, text, std::time::Instant::now());
    }

    fn publish_at(
        &mut self,
        bridge: &mut crate::a11y::Accessibility,
        ui: Option<&mut HostedSurface>,
        coordinates: crate::session::SurfaceCoordinates,
        text: &mut TextLayoutCache,
        now: std::time::Instant,
    ) -> Option<std::time::Instant> {
        let mut sampled_at = self.sampled_at;
        let next = crate::session::window::publish_accessibility(
            bridge,
            ui.map(|ui| (SURFACE, ui)),
            coordinates,
            (text, &mut ()),
            &mut sampled_at,
            now,
            |produce| {
                self.offers += 1;
                self.deliver(produce());
            },
        );
        self.sampled_at = sampled_at;
        next
    }

    fn deliver(&mut self, update: accesskit::TreeUpdate) {
        use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
        struct IgnoreChanges;
        impl TreeChangeHandler for IgnoreChanges {
            fn node_added(&mut self, _: &NodeRef<'_>) {}
            fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
            fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
            fn node_removed(&mut self, _: &NodeRef<'_>) {}
        }
        self.updates += 1;
        if let Some(tree) = &mut self.tree {
            tree.update_and_process_changes(update, &mut IgnoreChanges);
        } else {
            self.tree = Some(Tree::new(update, true));
        }
    }

    fn tree(&self) -> &accesskit_consumer::Tree {
        self.tree.as_ref().unwrap()
    }
}

fn accessibility_scroll_surface() -> (HostedSurface, NodeId) {
    use fret_core::layout::Overflow;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let scroll_view = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(30.0);
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    tree.spawn_child(
        scroll_view,
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(200.0);
            style.flex_shrink = 0.0;
        }),
    )
    .unwrap();
    (
        HostedSurface::new(tree, Default::default(), Default::default(), root),
        scroll_view,
    )
}

#[test]
fn native_accesskit_coalesces_scroll_geometry_and_flushes_the_settle() {
    use std::time::{Duration, Instant};

    use crate::a11y::Accessibility;
    use crate::driver_core::NativeScroll;
    use crate::session::SurfaceCoordinates;
    use fret_core::input::{InputDeviceId, PhysicalSequenceId, ScrollPhase, ScrollSourceId};

    let (mut ui, scroll_view) = accessibility_scroll_surface();
    let mut text = TextLayoutCache::new();
    let coordinates = SurfaceCoordinates::new([100, 30], 1.0, 1.0);
    ui.layout(coordinates.surface(), &mut text);
    let mut bridge = Accessibility::default();
    let mut consumer = Consumer::default();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut publish =
        |consumer: &mut Consumer, bridge: &mut Accessibility, ui: &mut HostedSurface, ms| {
            consumer.publish_at(bridge, Some(ui), coordinates, &mut text, at(ms))
        };
    assert_eq!(publish(&mut consumer, &mut bridge, &mut ui, 0), None);
    assert_eq!((consumer.offers, consumer.updates), (0, 0));
    bridge.set_active(true);
    publish(&mut consumer, &mut bridge, &mut ui, 0);
    let initial = (consumer.offers, consumer.updates);
    let viewport = bridge.published_id(scroll_view).unwrap();
    let tree_id = ui.tree_id;
    let scroll_y = |consumer: &Consumer| {
        consumer
            .tree()
            .state()
            .node_by_tree_local_id(viewport, tree_id)
            .unwrap()
            .data()
            .scroll_y()
    };

    let source = ScrollSourceId {
        device: InputDeviceId(1),
        pointer: PointerId::Mouse,
        sequence: PhysicalSequenceId(1),
    };
    let note_scroll = |ui: &mut HostedSurface, phase, ms| {
        let mut scroll = NativeScroll::cancel(source, ms * 1_000_000);
        scroll.sample.phase = phase;
        ui.accessibility_scroll.observe(scroll, at(ms));
    };
    for ms in (10..=90).step_by(10) {
        let phase = if ms == 10 {
            ScrollPhase::Started
        } else {
            ScrollPhase::Moved
        };
        note_scroll(&mut ui, phase, ms);
        assert!(ui.tree.set_scroll_offset(scroll_view, [0.0, ms as f32]));
        assert_eq!(
            publish(&mut consumer, &mut bridge, &mut ui, ms),
            Some(at(100))
        );
        assert_eq!(scroll_y(&consumer), Some(0.0));
        assert_eq!((consumer.offers, consumer.updates), initial);
    }
    assert_eq!(
        publish(&mut consumer, &mut bridge, &mut ui, 99),
        Some(at(100))
    );
    assert_eq!((consumer.offers, consumer.updates), initial);
    assert_eq!(publish(&mut consumer, &mut bridge, &mut ui, 100), None);
    assert_eq!(scroll_y(&consumer), Some(90.0));
    let at_deadline = (consumer.offers, consumer.updates);
    assert_eq!(at_deadline, (initial.0 + 1, initial.1 + 1));

    note_scroll(&mut ui, ScrollPhase::Moved, 110);
    assert!(ui.tree.set_scroll_offset(scroll_view, [0.0, 110.0]));
    assert_eq!(
        publish(&mut consumer, &mut bridge, &mut ui, 110),
        Some(at(200))
    );
    assert_eq!(scroll_y(&consumer), Some(90.0));
    assert_eq!((consumer.offers, consumer.updates), at_deadline);
    note_scroll(&mut ui, ScrollPhase::Ended, 111);
    assert_eq!(publish(&mut consumer, &mut bridge, &mut ui, 111), None);
    assert_eq!(scroll_y(&consumer), Some(110.0));
    let settled = (consumer.offers, consumer.updates);
    assert_eq!(settled, (at_deadline.0 + 1, at_deadline.1 + 1));
    assert_eq!(publish(&mut consumer, &mut bridge, &mut ui, 112), None);
    assert_eq!((consumer.offers, consumer.updates), settled);
}

#[test]
fn native_accesskit_waits_for_a_winning_touch_pan_before_coalescing() {
    use std::time::{Duration, Instant};

    use crate::a11y::Accessibility;
    use crate::session::{
        SurfaceCoordinates,
        driver::input::{InputStamp, dispatch_stamped_input},
    };
    use fret_core::input::{InputDeviceId, PointerCapture, PointerPhase};
    use fret_core::{InputOrigin, PointerButton};

    let (mut ui, viewport) = accessibility_scroll_surface();
    let mut text = TextLayoutCache::new();
    let coordinates = SurfaceCoordinates::new([100, 30], 1.0, 1.0);
    ui.tree.set_reduced_motion(true);
    ui.layout(coordinates.surface(), &mut text);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut consumer = Consumer::default();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    consumer.publish_at(&mut bridge, Some(&mut ui), coordinates, &mut text, at(0));
    let address = bridge.published_id(viewport).unwrap();
    let tree_id = ui.tree_id;
    let offset = |consumer: &Consumer| {
        consumer
            .tree()
            .state()
            .node_by_tree_local_id(address, tree_id)
            .unwrap()
            .data()
            .scroll_y()
    };

    assert!(ui.tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: viewport,
        pointer_lock: false,
        cancel_on_escape: false,
    }));
    assert!(ui.tree.set_scroll_offset(viewport, [0.0, 3.0]));
    assert_eq!(
        consumer.publish_at(&mut bridge, Some(&mut ui), coordinates, &mut text, at(5)),
        None
    );
    assert_eq!(offset(&consumer), Some(3.0));

    let device = InputDeviceId(7);
    let finger = PointerId::Touch(1);
    let dispatch = |ui: &mut HostedSurface, event: InputEvent| {
        dispatch_stamped_input(
            ui,
            &event,
            InputOrigin::Real,
            InputStamp::Pointer(device, None),
            |_| None,
        )
    };
    let _ = dispatch(
        &mut ui,
        PointerPhase::Down(PointerButton::Primary).at(finger, [10.0, 26.0]),
    );
    ui.observe_accessibility_pointer(device, finger);
    assert!(ui.active_touches.contains(&finger));
    assert!(ui.tree.set_scroll_offset(viewport, [0.0, 6.0]));
    assert_eq!(
        consumer.publish_at(&mut bridge, Some(&mut ui), coordinates, &mut text, at(10)),
        None
    );
    assert_eq!(offset(&consumer), Some(6.0));

    let _ = dispatch(
        &mut ui,
        PointerPhase::Move([0.0, -18.0]).at(finger, [10.0, 8.0]),
    );
    ui.observe_accessibility_pointer(device, finger);
    let scrolled = f64::from(ui.tree.scroll_offset(viewport)[1]);
    assert!(scrolled > 6.0);
    assert_eq!(
        consumer.publish_at(&mut bridge, Some(&mut ui), coordinates, &mut text, at(20)),
        Some(at(110))
    );
    assert_eq!(offset(&consumer), Some(6.0));

    let _ = dispatch(&mut ui, InputEvent::PointerCancel { id: finger });
    assert_eq!(
        consumer.publish_at(&mut bridge, Some(&mut ui), coordinates, &mut text, at(21)),
        None
    );
    assert_eq!(offset(&consumer), Some(scrolled));
}

#[test]
fn dock_accesskit_scroll_deadlines_belong_to_the_moving_pane() {
    use std::time::{Duration, Instant};

    use crate::driver_core::NativeScroll;
    use crate::session::{SurfaceCoordinates, Surfaces, docking::DockAccessibility};
    use fret_core::behaviors::KeepLifecycle;
    use fret_core::input::{InputDeviceId, PhysicalSequenceId, ScrollPhase, ScrollSourceId};

    let [(mut first, first_scroll), (mut second, second_scroll)] =
        std::array::from_fn(|_| accessibility_scroll_surface());
    let mut text = TextLayoutCache::new();
    let coordinates = SurfaceCoordinates::new([100, 30], 1.0, 1.0);
    for ui in [&mut first, &mut second] {
        ui.layout(coordinates.surface(), &mut text);
    }
    let other = SurfaceId(SURFACE.0 + 1);
    let mut surfaces = Surfaces::from([
        (SURFACE, (Box::new(first), KeepLifecycle::Keep)),
        (other, (Box::new(second), KeepLifecycle::Keep)),
    ]);
    let panes = [(SURFACE, 0.0), (other, 100.0)].map(|(id, x)| {
        let bounds = Rect::new(x, 0.0, 100.0, 30.0);
        (
            id,
            fret_dockspace::PanePlacement {
                surface: dockspace::SurfaceId::new(1),
                item: dockspace::ItemId::new(id.0),
                layout_bounds: bounds,
                clip: bounds,
            },
        )
    });
    let mapping = SurfaceCoordinates::new([200, 30], 1.0, 1.0).mapping();
    let mut dock = DockAccessibility::default();
    dock.set_active(true);
    let mut consumer = Consumer::default();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut publish =
        |dock: &mut DockAccessibility, surfaces: &mut Surfaces, consumer: &mut Consumer, ms| {
            dock.publish(
                &panes,
                Some(SURFACE),
                mapping,
                (surfaces, &mut text, &mut ()),
                at(ms),
                |update| consumer.deliver(update),
            );
            dock.next_scroll_update
        };
    let offset = |dock: &DockAccessibility, surfaces: &Surfaces, consumer: &Consumer, id, node| {
        let address = dock.panes[&id].bridge.published_id(node).unwrap();
        let tree_id = surfaces[&id].0.tree_id;
        consumer
            .tree()
            .state()
            .node_by_tree_local_id(address, tree_id)
            .unwrap()
            .data()
            .scroll_y()
    };
    assert_eq!(publish(&mut dock, &mut surfaces, &mut consumer, 0), None);

    let source = ScrollSourceId {
        device: InputDeviceId(1),
        pointer: PointerId::Mouse,
        sequence: PhysicalSequenceId(1),
    };
    let mut scroll = NativeScroll::cancel(source, 10_000_000);
    scroll.sample.phase = ScrollPhase::Started;
    let (first, _) = surfaces.get_mut(&SURFACE).unwrap();
    first.accessibility_scroll.observe(scroll, at(10));
    assert!(first.tree.set_scroll_offset(first_scroll, [0.0, 15.0]));
    assert!(
        surfaces
            .get_mut(&other)
            .unwrap()
            .0
            .tree
            .set_scroll_offset(second_scroll, [0.0, 20.0])
    );
    assert_eq!(
        publish(&mut dock, &mut surfaces, &mut consumer, 10),
        Some(at(100))
    );
    assert_eq!(
        offset(&dock, &surfaces, &consumer, SURFACE, first_scroll),
        Some(0.0)
    );
    assert_eq!(
        offset(&dock, &surfaces, &consumer, other, second_scroll),
        Some(20.0)
    );

    scroll.sample.phase = ScrollPhase::Cancelled;
    surfaces
        .get_mut(&SURFACE)
        .unwrap()
        .0
        .accessibility_scroll
        .observe(scroll, at(11));
    assert_eq!(publish(&mut dock, &mut surfaces, &mut consumer, 11), None);
    assert_eq!(
        offset(&dock, &surfaces, &consumer, SURFACE, first_scroll),
        Some(15.0)
    );
}

#[test]
fn accesskit_blur_resumes_a_toast_from_the_action_time() {
    use std::time::{Duration, Instant};

    use crate::a11y::Accessibility;
    use crate::session::SurfaceCoordinates;
    use accesskit::{Action, ActionRequest};
    use fret_base::{BaseRuntime, Toast};
    use fret_data::{DataStore, parse_blueprint};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
        export component Main() {
            toast_viewport(key: "deck", w: 140dp, default_expanded: true) {
                row(w: 140dp, h: 40dp) as part item {
                    button(key: "dismiss", w: 40dp, h: 40dp) as part toast_dismiss
                }
            }
        }
    "#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let dismiss = tree.find_by_key(root, "dismiss").unwrap();
    let deck = controls
        .control(tree.find_by_key(root, "deck").unwrap())
        .unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    ui.sample_control_clock(start);
    ui.controls
        .push_toast(
            &mut ui.tree,
            deck,
            Toast::new("Saved", Some(Duration::from_secs(1))),
        )
        .unwrap();
    let coordinates = SurfaceCoordinates::new([160, 90], 1.0, 1.0);
    let mut text = TextLayoutCache::new();
    ui.layout(coordinates.surface(), &mut text);
    assert_eq!(ui.control_timer_deadline(start), Some(at(1000)));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut consumer = Consumer::default();
    consumer.publish_at(&mut bridge, Some(&mut ui), coordinates, &mut text, start);
    let target = ui.tree_id;
    let request = |action, target_node| ActionRequest {
        action,
        target_node,
        target_tree: target,
        data: None,
    };
    assert!(ui.accessibility_action_at(
        SURFACE,
        &mut (),
        &bridge,
        request(Action::Focus, bridge.published_id(dismiss).unwrap()),
        at(250)
    ));
    assert_eq!(ui.tree.focused(), Some(dismiss));
    ui.sample_control_clock(at(250));
    assert_eq!(ui.control_timer_deadline(at(250)), None);
    consumer.publish_at(&mut bridge, Some(&mut ui), coordinates, &mut text, at(5000));
    assert!(ui.accessibility_action_at(
        SURFACE,
        &mut (),
        &bridge,
        request(Action::Blur, bridge.published_id(dismiss).unwrap()),
        at(5000)
    ));
    assert_eq!(ui.tree.focused(), None);
    ui.sample_control_clock(at(5010));
    assert_eq!(ui.control_timer_deadline(at(5010)), Some(at(5750)));
}

#[test]
fn native_window_and_dock_publish_virtual_items_and_route_their_reveal() {
    use crate::a11y::{Accessibility, VirtualItem, VirtualReveal, VirtualViewport};
    use crate::session::{SurfaceCoordinates, Surfaces, docking::DockAccessibility};
    use accesskit::{Action, ActionData, ActionRequest, ScrollHint, TreeUpdate};
    use fret_core::{behaviors::KeepLifecycle, layout::RevealAlignment};
    use std::time::Instant;

    struct Collection {
        container: NodeId,
        visible: std::ops::Range<usize>,
        last_reveal: Option<(SurfaceId, Action, [RevealAlignment; 2])>,
    }

    impl HostApp for Collection {
        fn publish_virtual_viewports(
            &mut self,
            _: SurfaceId,
            ui: &HostedSurface,
            bridge: &mut Accessibility,
        ) {
            bridge.set_virtual_viewport(
                &ui.tree,
                VirtualViewport {
                    container: self.container,
                    total_count: 100,
                    visible: self.visible.clone(),
                    fixed_nodes: &[],
                    a11y_focused_item: None,
                },
                |index| {
                    Some(VirtualItem {
                        key: index.to_string().into(),
                        node: None,
                    })
                },
            );
        }

        fn reveal_virtual_item(
            &mut self,
            surface: SurfaceId,
            ui: &mut HostedSurface,
            reveal: VirtualReveal,
            key: &str,
        ) -> bool {
            assert_eq!(reveal.container, self.container);
            let index = key.parse::<u16>().unwrap();
            self.last_reveal = Some((surface, reveal.action, reveal.alignment));
            ui.tree
                .set_scroll_offset(reveal.container, [0.0, f32::from(index) * 20.0])
        }
    }

    let row_address = |updates: &[TreeUpdate], tree| {
        updates
            .iter()
            .filter(|update| update.tree_id == tree)
            .flat_map(|update| &update.nodes)
            .find_map(|(id, node)| (node.label() == Some("Row 4")).then_some(*id))
            .unwrap()
    };
    let coords = SurfaceCoordinates::new([100, 30], 1.0, 1.0);
    let mut text = TextLayoutCache::new();
    let (mut ui, container) = accessibility_scroll_surface();
    ui.layout(coords.surface(), &mut text);
    let mut app = Collection {
        container,
        visible: 0..2,
        last_reveal: None,
    };
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let now = Instant::now();
    let mut updates = Vec::new();
    let mut sampled = None;
    crate::session::window::publish_accessibility(
        &mut bridge,
        Some((SURFACE, &mut ui)),
        coords,
        (&mut text, &mut app),
        &mut sampled,
        now,
        |produce| updates.push(produce()),
    );
    let request = ActionRequest {
        action: Action::ScrollIntoView,
        target_node: row_address(&updates, ui.tree_id),
        target_tree: ui.tree_id,
        data: Some(ActionData::ScrollHint(ScrollHint::BottomEdge)),
    };
    assert!(ui.accessibility_action_at(SURFACE, &mut app, &bridge, request.clone(), now));
    assert_eq!(ui.tree.scroll_offset(container), [0.0, 60.0]);
    assert_eq!(
        app.last_reveal,
        Some((
            SURFACE,
            Action::ScrollIntoView,
            [RevealAlignment::Nearest, RevealAlignment::End]
        ))
    );
    app.visible = 80..82;
    crate::session::window::publish_accessibility(
        &mut bridge,
        Some((SURFACE, &mut ui)),
        coords,
        (&mut text, &mut app),
        &mut sampled,
        now,
        |produce| {
            let _ = produce();
        },
    );
    app.last_reveal = None;
    assert!(!ui.accessibility_action_at(SURFACE, &mut app, &bridge, request, now));
    assert_eq!(app.last_reveal, None);

    assert!(ui.tree.set_scroll_offset(container, [0.0; 2]));
    let pane = SurfaceId(SURFACE.0 + 1);
    let bounds = Rect::new(0.0, 0.0, 100.0, 30.0);
    let placement = fret_dockspace::PanePlacement {
        surface: dockspace::SurfaceId::new(1),
        item: dockspace::ItemId::new(pane.0),
        layout_bounds: bounds,
        clip: bounds,
    };
    app.visible = 0..2;
    let mut surfaces = Surfaces::from([(pane, (Box::new(ui), KeepLifecycle::Keep))]);
    let mut dock = DockAccessibility::default();
    dock.set_active(true);
    updates.clear();
    dock.publish(
        &[(pane, placement)],
        Some(pane),
        coords.mapping(),
        (&mut surfaces, &mut text, &mut app),
        now,
        |update| updates.push(update),
    );
    let ui = &mut surfaces.get_mut(&pane).unwrap().0;
    let request = ActionRequest {
        action: Action::ScrollIntoView,
        target_node: row_address(&updates, ui.tree_id),
        target_tree: ui.tree_id,
        data: Some(ActionData::ScrollHint(ScrollHint::TopLeft)),
    };
    assert!(ui.accessibility_action_at(pane, &mut app, &dock.panes[&pane].bridge, request, now));
    assert_eq!(ui.tree.scroll_offset(container), [0.0, 60.0]);
    assert_eq!(
        app.last_reveal,
        Some((pane, Action::ScrollIntoView, [RevealAlignment::Start; 2]))
    );
}

#[test]
fn warmed_virtual_viewport_scroll_allocates_only_provider_keys() {
    use crate::a11y::{Accessibility, GraftTarget, VirtualItem, VirtualViewport};
    use std::ops::Range;

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    let body = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let slots: Vec<_> = (0..64)
        .map(|_| {
            let branch = tree
                .spawn_child(body, NodeKind::Box, NodeStyle::default())
                .unwrap();
            tree.spawn_child(branch, NodeKind::Box, NodeStyle::default())
                .unwrap()
        })
        .collect();
    assert!(tree.set_focus_in(root, root));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let stage = |bridge: &mut Accessibility, visible: Range<usize>, total_count| {
        // Prepare the provider's owned keys outside the allocation measurement.
        let start = visible.start - 12;
        let mut keys: Vec<_> = (start..visible.end + 12)
            .map(|index| Some(index.to_string().into_boxed_str()))
            .collect();
        let pin = VirtualItem {
            key: "first row".into(),
            node: None,
        };
        let expected_lookups = keys.len();
        let allocations = allocation_counter::measure(|| {
            bridge.set_virtual_viewport(
                &tree,
                VirtualViewport {
                    container: root,
                    total_count,
                    visible,
                    fixed_nodes: &[],
                    a11y_focused_item: Some((0, pin)),
                },
                |index| {
                    Some(VirtualItem {
                        key: keys[index - start].take().unwrap(),
                        node: Some(slots[index % slots.len()]),
                    })
                },
            );
        });
        assert_eq!(expected_lookups, 56);
        assert!(keys.into_iter().all(|key| key.is_none()));
        allocations
    };
    let target = GraftTarget {
        tree_id: accesskit::TreeId::ROOT,
        scale: 1.0,
    };
    let mut consumer = Consumer::default();
    let survivor = slots[115 % slots.len()];
    let mut pinned = None;
    for total_count in [1_000, 100_000] {
        for start in 100..110 {
            let previous = bridge.published_id(survivor);
            let allocations = stage(&mut bridge, start..start + 32, total_count);
            for update in bridge.update(&tree, root, &mut text, target) {
                if start > 100 {
                    assert!(update.nodes.iter().all(|(id, _)| Some(*id) != previous));
                }
                consumer.deliver(update);
            }
            if previous.is_some() {
                assert_eq!(bridge.published_id(survivor), previous);
            }
            let state = consumer.tree().state();
            let owner = state
                .node_by_tree_local_id(bridge.published_id(root).unwrap(), target.tree_id)
                .unwrap();
            let focus = owner.data().active_descendant().unwrap();
            assert_eq!(focus, *pinned.get_or_insert(focus));
            if start >= 104 {
                assert_eq!(allocations.count_total, 0, "{allocations:?}");
            }
        }
    }
}

#[test]
fn idle_semantic_flush_keeps_pending_work_and_withholds_partial_updates() {
    use crate::a11y::Accessibility;
    use crate::session::{HostError, SurfaceCoordinates, UiSurfaceRuntime};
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
    let tree_id = ui.tree_id;
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut consumer = Consumer::default();
    consumer.publish(&mut bridge, Some(&mut ui), coordinates, &mut text);
    let node_id = bridge.published_id(status).unwrap();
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
            consumer.publish(&mut bridge, ui.map(|(_, ui)| ui), coordinates, &mut text);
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
#[cfg(feature = "backend-wgpu")]
fn idle_status_is_coalesced_per_window_without_a_gpu_submission() {
    use crate::a11y::Accessibility;
    use crate::session::{HostConfig, HostSession, SurfaceCoordinates};
    use accesskit::{Live, Role};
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
    if let Err(error) = host.ensure_gpu(None) {
        eprintln!("Native GPU submission counter test requires a GPU adapter: {error}");
        return;
    }
    let gpu = host.rendering.gpu.as_mut().unwrap();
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
        .node_by_tree_local_id(front.published_id(status).unwrap(), ui.tree_id)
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
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    let frames = Arc::new(AtomicUsize::new(0));
    let observer: Arc<dyn UiObserver> = Arc::new(Observer(frames.clone()));
    ui.tree.set_observer(Some(observer.clone()));
    let key = |repeat| InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Function(12), Default::default()),
        repeat,
    };
    assert!(
        !ui.inspector_input(SURFACE, &mut app, false, Default::default(), &key(false))
            .unwrap()
    );
    assert_eq!(ui.tree.surface_layers(ui.root).count(), 0);
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, Default::default(), &key(false))
            .unwrap()
    );
    assert!(ui.inspector.is_open());
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, Default::default(), &key(true))
            .unwrap()
    );
    assert!(ui.inspector.is_open());
    let _ = ui
        .step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(frames.load(Ordering::Relaxed), 1);
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, Default::default(), &key(false))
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
            assert!(
                ui.inspector_input(SURFACE, &mut app, true, Default::default(), &f12)
                    .unwrap()
            );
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
                assert!(
                    ui.inspector_input(SURFACE, &mut app, true, Default::default(), &f12)
                        .unwrap()
                );
            }
            assert!(!ui.inspector.is_open());
            assert!(Arc::ptr_eq(ui.tree.observer().unwrap(), &observer));
            assert_eq!(ui.tree.surface_layers(ui.root).count(), 0);
            if !replace_tree {
                assert!(ui.tree.kind(pick).is_none());
                assert!(ui.tree.len() < node_count);
            }
            assert!(
                ui.inspector_input(SURFACE, &mut app, true, Default::default(), &f12)
                    .unwrap()
            );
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
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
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
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, Default::default(), &f12)
            .unwrap()
    );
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
    let mut clipboard = ClipboardService::default();
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let event = phase.at(PointerId::Mouse, point);
        let mut response = surface_input(&mut ui, &event, |_| None);
        drain_actions(
            &mut app,
            &mut clipboard,
            (crate::HostWindowId::PRIMARY, SURFACE),
            &mut ui,
            Some(&event),
            &mut response,
            &mut text,
        );
    }
    let select = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [1.0, 1.0]);
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, Default::default(), &select)
            .unwrap()
    );
    assert_eq!(ui.tree.layer_surface(top.root), Some(ui.root));
    assert!(
        ui.inspector_input(SURFACE, &mut app, true, Default::default(), &f12)
            .unwrap()
    );
    assert_eq!(
        ui.tree
            .surface_layers(ui.root)
            .map(|layer| layer.root)
            .collect::<Vec<_>>(),
        [modal]
    );
}

#[test]
fn dock_chrome_publishes_tablist_tabs_close_and_overflow_actions() {
    use std::collections::HashMap;
    use std::time::Instant;

    use accesskit::Role;
    use dockspace::{
        DockLayout, DockNode, DockPolicy, Dockspace, ItemId, LayoutDirection, LogicalRect,
    };
    use fret_core::behaviors::KeepLifecycle;
    use fret_dockspace::{DockChromeState, StaticMetrics, TabLabelMeasurer, TabTextNodes};

    use crate::session::{
        SurfaceCoordinates, Surfaces,
        docking::{DockA11yChrome, DockAccessibility, DockChromeAction},
    };

    let s1 = SurfaceId(10);
    let s2 = SurfaceId(11);
    let s3 = SurfaceId(12);
    let s4 = SurfaceId(13);
    let items = [s1, s2, s3, s4].map(|s| ItemId::new(s.0));
    let dock = Dockspace::from_layout(
        DockLayout::single(DockNode::tabs(items)),
        DockPolicy::default(),
    )
    .unwrap();
    let mut chrome = DockChromeState::new();
    chrome.strip_config.min_tab_width = 120.0;
    chrome.strip_config.max_tab_width = 120.0;
    let mut text = TextLayoutCache::new();
    let mut titles = TabTextNodes::new();
    let text_style = fret_core::text::TextStyle::default();
    let style = text_style.resolve(fret_core::layout::Direction::Ltr, None, 14.0);
    let mut measurer = TabLabelMeasurer::new(&mut text, &mut titles, style, 1.0);
    // Narrow 260px viewport forces tabs 3..4 to overflow and exposes the overflow trigger button.
    let solved = chrome
        .solve(
            &dock,
            dock.primary_surface(),
            LogicalRect::new(0.0, 0.0, 260.0, 200.0).unwrap(),
            LayoutDirection::Ltr,
            &StaticMetrics::default(),
            &mut measurer,
        )
        .unwrap();

    let empty_surface = || {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        HostedSurface::new(
            tree,
            fret_data::DataStore::new(),
            fret_base::BaseRuntime::default(),
            root,
        )
    };
    let mut surfaces = Surfaces::from([
        (s1, (Box::new(empty_surface()), KeepLifecycle::Keep)),
        (s2, (Box::new(empty_surface()), KeepLifecycle::Keep)),
        (s3, (Box::new(empty_surface()), KeepLifecycle::Keep)),
        (s4, (Box::new(empty_surface()), KeepLifecycle::Keep)),
    ]);
    let panes: Vec<_> = solved
        .panes()
        .iter()
        .copied()
        .map(|pane| (SurfaceId(pane.item.get()), pane))
        .collect();
    let mapping = SurfaceCoordinates::new([260, 200], 1.0, 1.0).mapping();
    let bindings = HashMap::new();
    let mut a11y = DockAccessibility::default();
    a11y.set_active(true);
    let mut updates = Vec::new();
    a11y.publish_with_chrome(
        (
            &panes,
            Some(DockA11yChrome {
                surface: &solved,
                dock: &dock,
                bindings: &bindings,
            }),
        ),
        Some(s1),
        mapping,
        (&mut surfaces, &mut text, &mut ()),
        Instant::now(),
        |update| updates.push(update),
    );

    let root_update = updates
        .iter()
        .find(|u| u.tree_id == accesskit::TreeId::ROOT && !u.nodes.is_empty())
        .expect("root accesskit update with dock chrome");
    let tablists: Vec<_> = root_update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == Role::TabList)
        .collect();
    let tabs: Vec<_> = root_update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == Role::Tab)
        .collect();
    let buttons: Vec<_> = root_update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == Role::Button)
        .collect();

    assert_eq!(tablists.len(), 1);
    assert_eq!(
        tabs.len(),
        4,
        "all tabs including overflowed members must be exposed to AT"
    );
    assert!(
        tabs.iter()
            .any(|(_, node)| node.is_selected() == Some(true))
    );
    assert!(tabs.iter().all(|(id, _)| matches!(
        a11y.chrome_action(*id),
        Some(DockChromeAction::ActivateTab { .. })
    )));
    assert!(buttons.iter().any(|(id, node)| {
        node.label() == Some("More tabs")
            && matches!(
                a11y.chrome_action(*id),
                Some(DockChromeAction::ToggleOverflow { .. })
            )
    }));
    assert!(buttons.iter().any(|(id, _)| {
        matches!(
            a11y.chrome_action(*id),
            Some(DockChromeAction::CloseTab { .. })
        )
    }));
}

#[test]
fn dock_container_show_reveals_clipped_tab_via_ensure_tab_visible() {
    use dockspace::{DockLayout, DockNode, ItemId, LayoutDirection, LogicalRect};
    use fret_core::behaviors::KeepLifecycle;
    use fret_dockspace::{StaticMetrics, TabLabelMeasurer, TabTextNodes};

    use crate::session::HostSession;

    let empty_surface = || {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        HostedSurface::new(
            tree,
            fret_data::DataStore::new(),
            fret_base::BaseRuntime::default(),
            root,
        )
    };
    let s1 = SurfaceId::ROOT;
    let s2 = SurfaceId(21);
    let s3 = SurfaceId(22);
    let s4 = SurfaceId(23);
    let mut session = HostSession::new(crate::HostConfig::default(), empty_surface());
    for s in [s2, s3, s4] {
        assert!(session.add_tab(s, empty_surface(), KeepLifecycle::Keep));
    }
    session
        .set_dockspace(DockLayout::single(DockNode::tabs([
            ItemId::new(s1.0),
            ItemId::new(s2.0),
            ItemId::new(s3.0),
            ItemId::new(s4.0),
        ])))
        .unwrap();

    let dock = session.dock.as_mut().unwrap();
    dock.chrome.strip_config.min_tab_width = 120.0;
    dock.chrome.strip_config.max_tab_width = 120.0;
    let mut text = TextLayoutCache::new();
    let mut titles = TabTextNodes::new();
    let text_style = fret_core::text::TextStyle::default();
    let style = text_style.resolve(fret_core::layout::Direction::Ltr, None, 14.0);
    let bounds = LogicalRect::new(0.0, 0.0, 260.0, 200.0).unwrap();

    // First solve shows tab 1 (scroll_offset == 0); tab 4 is clipped off the right edge.
    let initial = {
        let mut measurer = TabLabelMeasurer::new(&mut text, &mut titles, style, 1.0);
        dock.chrome
            .solve(
                &dock.dock,
                dock.dock.primary_surface(),
                bounds,
                LayoutDirection::Ltr,
                &StaticMetrics::default(),
                &mut measurer,
            )
            .unwrap()
    };
    let tabs_node = initial.layout().all_tabs().next().unwrap().node;
    assert_eq!(initial.strip(tabs_node).unwrap().scroll_offset, 0.0);

    // Programmatically activating clipped tab 4 marks pending_reveal and scrolls it into view on prepare.
    dock.show(s4).unwrap();
    assert_eq!(dock.pending_reveal, Some(ItemId::new(s4.0)));
    let empty_app = ();
    let prepared = dock
        .prepare(&empty_app, &mut text, [260.0, 200.0], 1.0)
        .unwrap();
    assert_eq!(dock.pending_reveal, None);
    let strip = prepared.strip(tabs_node).unwrap();
    assert!(
        strip.scroll_offset > 0.0,
        "ensure_tab_visible must advance strip scroll_offset to reveal clipped tab"
    );
    assert!(
        strip
            .tabs
            .iter()
            .any(|tab| tab.key == dockspace::TabKey::Item(ItemId::new(s4.0))),
        "activated tab must appear in visible strip tabs after reveal"
    );
}
