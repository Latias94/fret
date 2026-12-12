//! Frame processing, presentation, GPU recovery and idle scheduling.

use std::time::{Duration, Instant};

use fret_core::text::TextLayoutCache;
use fret_core::{FrameClockSample, InputResponse, WakeDemand};
use fret_data::frame::{SurfaceFrameInput, SurfaceFrameResult};
use fret_dockspace::SolvedSurface;
#[cfg(feature = "backend-cpu")]
use fret_render::DamageRegion;
use fret_render::DrawList;
#[cfg(feature = "backend-wgpu")]
use fret_wgpu::{FrameStats, PassTargetKey};
use winit::event_loop::{ActiveEventLoop, ControlFlow};

use super::super::docking::DockContainer;
#[cfg(feature = "vello")]
use super::super::gpu::VectorFrame;
use super::super::window::{NativeWindow, live_window};
#[cfg(feature = "backend-wgpu")]
use super::super::{DeviceErrorState, gpu::gpu_error, window::WindowGpu};
use super::super::{
    FrameRequests, HostApp, HostCommand, HostError, HostSession, HostedSurface, RedrawPolicy,
    SurfacePaintIdentity, Surfaces,
};
use super::dock_paint::{DockPalette, Painter, compose_pane, compose_surface};
use super::drag::MOUSE_CANCEL;
use super::input::{RawReleaseWait, apply_input_lock, redraw_after_input};
use super::{ActionServices, Driver, deliver_host_effects, publish_host_effects};
#[cfg(feature = "backend-cpu")]
use crate::cpu::PresentFrame;
use crate::{HostWindowId, SurfaceId};

enum PresentedFrame {
    #[cfg(feature = "backend-wgpu")]
    Wgpu(FrameStats),
    #[cfg(feature = "backend-cpu")]
    Cpu(Option<fret_cpu::CpuFrameStats>),
}

struct RedrawActions<'a> {
    services: ActionServices<'a>,
    commands: &'a mut Vec<HostCommand>,
}

struct AdmittedWindowFrame {
    surface: SurfaceId,
    input: SurfaceFrameInput,
    clock: FrameClockSample,
}

impl HostSession {
    pub(super) fn wake_texture_consumers(&mut self) {
        let uploads = &self.rendering.uploads;
        let revision = uploads.revision();
        if self.texture_wake_revision == revision {
            return;
        }
        self.texture_wake_revision = revision;
        for (&id, window) in &self.windows {
            if window.retiring || window.texture_revision == revision {
                continue;
            }
            let list = self
                .dock
                .as_ref()
                .filter(|_| id == HostWindowId::PRIMARY)
                .map(|dock| &dock.list)
                .or_else(|| {
                    window
                        .pending
                        .or(window.active)
                        .and_then(|surface| self.surfaces.get(&surface))
                        .map(|(ui, _)| &ui.list)
                });
            if list.is_some_and(|list| uploads.has_updates_for(list, window.texture_revision)) {
                window.request_redraw();
            }
        }
    }
}

impl RedrawActions<'_> {
    fn admit(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        app: &mut impl HostApp,
        text: &mut TextLayoutCache,
        input: SurfaceFrameInput,
        now: Instant,
    ) -> Result<FrameClockSample, HostError> {
        let clock = ui.native_frame_clock(input.delta_seconds, now);
        let mut response = InputResponse::default();
        let effects =
            publish_host_effects(app, surface, ui, &mut response, text, Some((input, clock)))?;
        let error =
            if effects.actions.is_empty() && effects.cues.is_empty() && !effects.has_settlements {
                effects.error
            } else {
                let (commands, error) = deliver_host_effects(
                    app,
                    self.services.reborrow(),
                    surface,
                    ui,
                    None,
                    &mut response,
                    text,
                    effects,
                );
                self.commands.extend(commands);
                error
            };
        if let Some(error) = error {
            return Err(error);
        }
        Ok(clock)
    }
}

fn compose_dock<A: HostApp>(
    dock: &mut DockContainer,
    surface: &SolvedSurface,
    window: &mut NativeWindow,
    (surfaces, app): (&mut Surfaces, &mut A),
    text: &mut TextLayoutCache,
    actions: &mut RedrawActions<'_>,
    mut before: impl FnMut(
        &mut A,
        SurfaceId,
        &mut HostedSurface,
        SurfaceFrameInput,
        &mut TextLayoutCache,
    ) -> Result<FrameRequests, HostError>,
) -> Result<Vec<SurfaceId>, HostError> {
    let now = Instant::now();
    let dt = crate::driver_core::sequential_frame_clock(&mut window.frame, now)
        .sim_delta
        .as_secs_f32();
    dock.epoch = dock.epoch.wrapping_add(1);
    let epoch = dock.epoch;
    let mut list = std::mem::take(&mut dock.list);
    let mut titles = std::mem::take(&mut dock.titles);
    #[cfg(feature = "backend-wgpu")]
    let mut slots = std::mem::take(&mut dock.slot_placements);
    #[cfg(feature = "backend-wgpu")]
    slots.clear();
    list.clear();
    list.set_font_scope(text.font_scope());
    let mapping = window.coordinates.mapping();
    let mut siblings = Vec::new();
    let palette =
        DockPalette::from_environment(window.environment.theme, window.environment.high_contrast);
    let result = compose_surface(&mut list, mapping, |list| {
        fret_dockspace::paint_surface(
            surface,
            &mut Painter {
                list,
                text,
                titles: &mut titles,
                strips: surface.strips(),
                scale: mapping.scale(),
                palette,
                pane: |pane: fret_dockspace::PanePlacement,
                       list: &mut DrawList,
                       text: &mut TextLayoutCache| {
                    let surface = dock.surface(pane.item);
                    let (ui, _) = surfaces
                        .get_mut(&surface)
                        .ok_or(HostError::MissingSurface(surface))?;
                    let _ = ui.tree.take_anim_frame_request();
                    if window.active == Some(surface) {
                        window.caret_clock.tick(ui, now);
                    }
                    let mut input = window.pane_input(pane, ui, dt, epoch, mapping);
                    window.sync_surface_environment(surface, ui, app, &mut input);
                    let clock = actions.admit(surface, ui, app, text, input, now)?;
                    ui.layout_with_app(surface, input, text, app);
                    let revision = ui.store.value_revision();
                    let requests = before(app, surface, ui, input, text)?;
                    ui.request_publication_after(revision);
                    let frame = ui.finish_app_frame(surface, input, clock, text, app)?;
                    compose_pane(list, &ui.list, pane, |id| {
                        #[cfg(feature = "backend-wgpu")]
                        {
                            let placement = slots.len() as u32;
                            slots.push((surface, id));
                            placement
                        }
                        #[cfg(not(feature = "backend-wgpu"))]
                        id
                    })?;
                    siblings.extend(requests.siblings);
                    if redraw_after_frame(ui, requests.redraw, frame) {
                        window.request_redraw();
                    }
                    Ok(())
                },
            },
        )
    });
    dock.list = list;
    dock.titles = titles;
    #[cfg(feature = "backend-wgpu")]
    {
        dock.slot_placements = slots;
    }
    result.map(|()| siblings)
}

fn begin_window_frame(
    window: &mut NativeWindow,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
    actions: &mut RedrawActions<'_>,
) -> Result<(SurfaceFrameInput, FrameClockSample), HostError> {
    let now = Instant::now();
    let _ = ui.tree.take_anim_frame_request();
    // Admission uses the uncapped timestamp for Real motion, timers, and shortcuts.
    let dt = crate::driver_core::sequential_frame_clock(&mut window.frame, now)
        .sim_delta
        .as_secs_f32();
    // The source window owns the clock until a pending presentation is accepted.
    if window.active == Some(surface) {
        window.caret_clock.tick(ui, now);
    }
    let mut input = window.frame_input(ui, dt);
    window.sync_surface_environment(surface, ui, app, &mut input);
    let clock = actions.admit(surface, ui, app, text, input, now)?;
    input.force_extract = window.extracted != Some(ui.paint_identity(surface));
    if input.force_extract && window.popup.is_none() {
        ui.layout_with_app(surface, input, text, app);
    }
    Ok((input, clock))
}

fn step_window_frame(
    window: &mut NativeWindow,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
    frame: (&mut SurfaceFrameInput, FrameClockSample),
) -> Result<SurfaceFrameResult, HostError> {
    let result = step_surface_frame(&mut window.extracted, surface, ui, app, text, frame)?;
    window.set_ui_cursor(ui.cursor_with_app(surface, app));
    Ok(result)
}

fn step_surface_frame(
    extracted: &mut Option<SurfacePaintIdentity>,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
    (input, clock): (&mut SurfaceFrameInput, FrameClockSample),
) -> Result<SurfaceFrameResult, HostError> {
    // The application's before-frame hook can replace the tree or root.
    let identity = ui.paint_identity(surface);
    input.force_extract |= *extracted != Some(identity);
    let result = ui.finish_app_frame(surface, *input, clock, text, app)?;
    *extracted = Some(identity);
    Ok(result)
}

#[cfg(feature = "backend-cpu")]
fn cpu_frame_damage(ui: &HostedSurface, result: SurfaceFrameResult, force: bool) -> DamageRegion {
    if force {
        DamageRegion::FULL
    } else if result.repainted {
        ui.paint_cache.damage_region()
    } else {
        DamageRegion::EMPTY
    }
}

#[cfg(feature = "backend-wgpu")]
fn validate_submission(
    errors: &DeviceErrorState,
    validate: impl FnOnce() -> Option<HostError>,
) -> Result<bool, HostError> {
    let Some(error) = errors.if_live(validate) else {
        return Ok(false);
    };
    if errors.is_lost() {
        return Ok(false);
    }
    error.map_or(Ok(true), Err)
}

fn redraw_after_frame(
    ui: &mut HostedSurface,
    policy: RedrawPolicy,
    frame: SurfaceFrameResult,
) -> bool {
    let requested = ui.tree.take_anim_frame_request();
    requested
        || policy == RedrawPolicy::Continuous
        || frame.motion_busy
        || ui.tree.has_active_animations()
        || ui.store.has_pending_layout_feedback(&ui.tree, ui.root)
        || ui.wake_demand(0).demand == WakeDemand::ContinuousFrame
}

#[cfg(feature = "backend-wgpu")]
fn recorded_frame(pass: &fret_wgpu::UiPassState, continuous: &mut bool) -> FrameStats {
    *continuous |= pass.has_deferred_glyphs();
    pass.last_stats()
}

#[cfg(feature = "backend-cpu")]
fn schedule_cpu_sim(window: &mut NativeWindow, continuous: bool) {
    // A retained software frame can have no pixel damage, so it cannot rely on
    // the presentation backend to pace the next step.
    window.sim_frame_at = continuous
        .then(|| window.frame.unwrap_or_else(Instant::now) + Duration::from_nanos(16_666_667));
}

fn control_timer_redraw<'a>(
    surfaces: impl IntoIterator<Item = &'a HostedSurface>,
    now: Instant,
) -> (bool, Option<Instant>) {
    let mut continuous = false;
    let next = surfaces
        .into_iter()
        .filter_map(|ui| {
            let demand = ui.wake_demand(ui.control_clock_ns(now)).demand;
            if demand == WakeDemand::ContinuousFrame {
                continuous = true;
                return None;
            }
            ui.instant_at_deadline(demand)
                .or_else(|| ui.control_timer_deadline(now))
        })
        .min();
    if continuous || next.is_some_and(|deadline| deadline <= now) {
        (true, None)
    } else {
        (false, next)
    }
}

type ActiveSurface<'ui> = Option<(SurfaceId, &'ui mut HostedSurface)>;

fn flush_active_semantics<'ui>(
    active: ActiveSurface<'ui>,
    pending: &mut bool,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
) -> Result<(ActiveSurface<'ui>, bool), HostError> {
    let Some((surface, ui)) = active else {
        return Ok((None, false));
    };
    let redraw = if *pending {
        ui.flush_mounts_with_app(surface, None, text, app)?;
        *pending = false;
        redraw_after_input(&ui.tree, false)
    } else {
        false
    };
    Ok((Some((surface, ui)), redraw))
}

fn flush_window_semantics(
    id: HostWindowId,
    window: &mut NativeWindow,
    surfaces: &mut Surfaces,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
    now: Instant,
) -> Option<Instant> {
    let active = window.active_surface(surfaces);
    let (ui, redraw) = match flush_active_semantics(active, &mut window.semantic_flush, app, text) {
        Ok(update) => update,
        Err(error) => {
            app.on_error(id, &error.to_string());
            return None;
        }
    };
    if redraw {
        window.request_redraw();
    }
    window.publish_accessibility(ui, app, text, now)
}

pub(super) fn finish_presentation<H>(
    host: &mut H,
    settle: impl FnOnce(&mut H) -> bool,
    take_lock: impl FnOnce(&mut H) -> Option<bool>,
    apply_lock: impl FnOnce(&mut H, InputResponse),
) -> bool {
    if !settle(host) {
        return false;
    }
    if let Some(lock) = take_lock(host) {
        apply_lock(
            host,
            InputResponse {
                pointer_lock: Some(lock),
                ..Default::default()
            },
        );
    }
    true
}

impl<A: HostApp> Driver<A> {
    fn settle_frame(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
    ) -> bool {
        let activate = match self.accept_dock_window_frame(id, surface) {
            Ok(activate) => activate,
            Err(error) => {
                self.app.on_error(id, &error.to_string());
                self.drop_frame(event_loop, id);
                self.request_dock_redraw();
                return false;
            }
        };
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return false;
        };
        if window
            .pending
            .take_if(|pending| *pending == surface)
            .is_some()
        {
            let previous = window.show(Some(surface), &mut host.surfaces, Instant::now());
            window.reveal_on_present();
            if activate {
                window.activate();
            }
            if let Some(popup) = &mut window.popup
                && let Some((ui, _)) = host.surfaces.get(&surface)
            {
                popup.mark_presented(id, ui);
            }
            if let Some(previous) = previous.filter(|previous| *previous != surface) {
                self.suspend(event_loop, previous);
            }
            self.remember_document(id, surface);
            self.sync_window_input(event_loop, id);
        }
        true
    }

    pub(in crate::session) fn drop_frame(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) {
        if self.recover_dock_window_frame(event_loop, id) {
            return;
        }
        let host = &mut self.session;
        if let Some(window) = live_window(&mut host.windows, id)
            && window.pending.take().is_some()
        {
            window.extracted = None;
            if window.active.is_some() {
                window.request_redraw();
            } else {
                host.retire(event_loop, id);
            }
        }
    }

    pub(super) fn redraw(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) -> Result<(), HostError> {
        #[cfg(feature = "backend-cpu")]
        let software = self.session.rendering.cpu.is_some();
        #[cfg(not(feature = "backend-cpu"))]
        let software = false;
        #[cfg(feature = "backend-wgpu")]
        if !software
            && self
                .session
                .rendering
                .gpu
                .as_ref()
                .is_none_or(|gpu| gpu.errors.is_lost())
        {
            return Ok(());
        }
        if !self.sync_popup(event_loop, id, true) {
            return Ok(());
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return Ok(());
        };
        if window.coordinates.pixels.contains(&0) || window.occluded {
            return Ok(());
        }
        let mut commands = Vec::new();
        let result = self.redraw_admitted(event_loop, id, software, &mut commands);
        self.commands(event_loop, commands);
        let blocked = self.session.modal_blocks_target(id, None);
        let host = &mut self.session;
        if let Some(window) = live_window(&mut host.windows, id) {
            let mut ui = window
                .active
                .and_then(|surface| host.surfaces.get_mut(&surface).map(|(ui, _)| ui.as_mut()));
            if result.is_err()
                && let Some(ui) = ui.as_deref_mut()
            {
                let unlock = ui.tree.take_pointer_lock_request().filter(|&lock| !lock);
                apply_input_lock(
                    &ui.tree,
                    unlock,
                    window.scrub_press,
                    |lock, hide, fallback| window.pointer_lock(lock, hide, fallback),
                );
            }
            if blocked {
                window.retire_ime_session(ui);
            } else if result.is_ok() {
                window.settle_ime(ui, &mut host.text);
            }
        }
        result
    }

    fn redraw_admitted(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        #[cfg_attr(not(feature = "backend-cpu"), allow(unused_variables))] software: bool,
        commands: &mut Vec<HostCommand>,
    ) -> Result<(), HostError> {
        let host = &mut self.session;
        let is_dock = id == HostWindowId::PRIMARY && host.dock.is_some();
        let Some(window) = live_window(&mut host.windows, id) else {
            return Ok(());
        };
        let frame = if let Some(surface) = window.pending.or(window.active).filter(|_| !is_dock) {
            let (ui, _) = host
                .surfaces
                .get_mut(&surface)
                .ok_or(HostError::MissingSurface(surface))?;
            let (input, clock) = begin_window_frame(
                window,
                surface,
                ui,
                &mut self.app,
                &mut host.text,
                &mut RedrawActions {
                    services: (
                        &mut host.clipboard,
                        &mut host.on_action,
                        &mut host.rendering.uploads,
                    )
                        .into(),
                    commands,
                },
            )?;
            let mut frame = AdmittedWindowFrame {
                surface,
                input,
                clock,
            };
            if window.popup.is_some() {
                if !self.sync_popup(event_loop, id, false) {
                    return Ok(());
                }
                let host = &mut self.session;
                let window =
                    live_window(&mut host.windows, id).ok_or(HostError::WindowUnavailable(id))?;
                let (ui, _) = host
                    .surfaces
                    .get(&surface)
                    .ok_or(HostError::MissingSurface(surface))?;
                frame.input = window.frame_input(ui, clock.dt_seconds);
                frame.input.force_extract = window.extracted != Some(ui.paint_identity(surface));
            }
            Some(frame)
        } else {
            None
        };
        #[cfg(feature = "backend-cpu")]
        if software {
            return self.redraw_cpu(event_loop, id, frame, commands);
        }
        #[cfg(feature = "backend-wgpu")]
        return self.redraw_gpu(event_loop, id, frame, commands);
        #[cfg(not(feature = "backend-wgpu"))]
        {
            let _ = frame;
            Err(HostError::BackendUnavailable)
        }
    }

    #[cfg(feature = "backend-wgpu")]
    fn redraw_gpu(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        admitted: Option<AdmittedWindowFrame>,
        commands: &mut Vec<HostCommand>,
    ) -> Result<(), HostError> {
        use wgpu::CurrentSurfaceTexture as Acquire;
        let host = &mut self.session;
        let (Some(window), Some(gpu)) = (
            live_window(&mut host.windows, id),
            host.rendering.gpu.as_mut(),
        ) else {
            return Ok(());
        };
        window.configure_surface(gpu);
        let Some(graphics) = &window.gpu else {
            let instance = host
                .rendering
                .instance
                .as_ref()
                .expect("active GPU instance");
            let surface = crate::surface::create_surface(instance, window.window.clone())?;
            let size = window.window.surface_size();
            if let Some(graphics) = WindowGpu::new(surface, gpu, size.into(), window.options.gpu())?
            {
                window.install_gpu(graphics, size);
            }
            return Ok(());
        };
        let (frame, suboptimal) = match graphics.surface.get_current_texture() {
            Acquire::Success(frame) => (frame, false),
            Acquire::Suboptimal(frame) => (frame, true),
            Acquire::Timeout => {
                window.request_redraw();
                return Ok(());
            }
            Acquire::Occluded => {
                if !window.revealed && window.window.is_visible() != Some(true) {
                    window.window.set_visible(true);
                    window.request_redraw();
                }
                return Ok(());
            }
            status @ (Acquire::Outdated | Acquire::Lost) => {
                if gpu.errors.is_lost() {
                    return Ok(());
                }
                if matches!(status, Acquire::Lost) {
                    window.gpu = None;
                    window.request_redraw();
                } else {
                    window.refresh_surface(gpu);
                    window.configure_surface(gpu);
                }
                return Ok(());
            }
            Acquire::Validation if gpu.errors.is_lost() => return Ok(()),
            Acquire::Validation => return Err(gpu_error("invalid surface configuration")),
        };
        if id == HostWindowId::PRIMARY && host.dock.is_some() {
            return self.redraw_dock_gpu(event_loop, frame, suboptimal, commands);
        }
        let Some(AdmittedWindowFrame {
            surface,
            mut input,
            clock,
        }) = admitted
        else {
            present_clear(window, gpu, frame, graphics.clear_color);
            window.clear_compositor_layers(id, &mut self.app);
            if suboptimal {
                window.refresh_surface(gpu);
            }
            return Ok(());
        };
        let (ui, _) = host
            .surfaces
            .get_mut(&surface)
            .ok_or(HostError::MissingSurface(surface))?;
        let validation = (window.pending.is_some() || !window.revealed)
            .then(|| gpu.device.push_error_scope(wgpu::ErrorFilter::Validation));
        #[cfg(feature = "vello")]
        let mut validation = validation;
        let screen = input.render_surface();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let revision = ui.store.value_revision();
        let FrameRequests { redraw, siblings } =
            self.app
                .before_frame(surface, ui, gpu, &mut encoder, input, &mut host.text);
        if gpu.errors.is_lost() {
            return Ok(());
        }
        #[cfg(feature = "vello")]
        let mut prepass = host
            .rendering
            .vectors
            .get_or_insert_with(|| fret_wgpu::VelloLayerRenderer::new(&gpu.device, &gpu.queue))
            .begin_prepass();
        #[cfg(feature = "vello")]
        self.app.vector_frame(
            surface,
            ui,
            VectorFrame::new(&mut prepass, &mut encoder, screen)
                .with_validation(&gpu.device, &mut validation),
        )?;
        ui.request_publication_after(revision);
        gpu.sync_uploads(&host.rendering.uploads)?;
        #[cfg(feature = "vello")]
        let mut registry = gpu.renderer.texture_transaction();
        #[cfg(feature = "vello")]
        let prepass = prepass
            .stage_registry(|layer, desc| registry.stage(fret_render::TextureId(layer.0), desc))?;
        #[cfg(feature = "vello")]
        let renderer = &mut registry;
        #[cfg(not(feature = "vello"))]
        let renderer = &mut gpu.renderer;
        let result = step_window_frame(
            window,
            surface,
            ui,
            &mut self.app,
            &mut host.text,
            (&mut input, clock),
        )?;
        let graphics = window.gpu.as_mut().expect("acquired window surface");
        let target = PassTargetKey::new(graphics.config.format);
        #[cfg(feature = "devtools")]
        let inspector_trace = ui.inspector_wants_batch_trace();
        #[cfg(not(feature = "devtools"))]
        let inspector_trace = false;
        let app_trace = self.app.wants_batch_trace(surface);
        if inspector_trace || app_trace {
            let (_, mut trace) = renderer.prepare_with_trace(
                &mut graphics.pass,
                &gpu.queue,
                &ui.list,
                target,
                screen,
                &host.text,
            )?;
            #[cfg(feature = "devtools")]
            if inspector_trace && app_trace {
                let batches: Vec<_> = trace.collect();
                ui.inspector_batch_trace(batches.iter().copied());
                self.app.batch_trace(surface, &mut batches.into_iter());
            } else if inspector_trace {
                ui.inspector_batch_trace(trace);
            } else {
                self.app.batch_trace(surface, &mut trace);
            }
            #[cfg(not(feature = "devtools"))]
            self.app.batch_trace(surface, &mut trace);
        } else {
            renderer.prepare_with_resolver(
                &mut graphics.pass,
                &gpu.queue,
                &ui.list,
                target,
                screen,
                &host.text,
            )?;
        }
        let mut continuous =
            host.driver
                .continues(surface, false, self.app.sim_clock_active(surface));
        window.compositor_frame.placements.clear();
        graphics.record(
            renderer,
            &mut encoder,
            &frame.texture,
            host.rendering.slots.same_pass_callback(
                |id| Some((surface, id)),
                target,
                graphics.paper_white,
                (&gpu.device, &gpu.queue),
                &mut window.compositor_frame.placements,
                |surface| continuous |= host.driver.continues(surface, true, false),
            ),
        )?;
        let stats = recorded_frame(&graphics.pass, &mut continuous);
        let _submission = gpu.submissions.submit(&gpu.queue, encoder.finish());
        // A rejected command buffer can still return a submission index.
        if !validate_submission(&gpu.errors, || {
            validation
                .and_then(|scope| pollster::block_on(scope.pop()))
                .map(gpu_error)
        })? {
            return Ok(());
        }
        #[cfg(feature = "vello")]
        {
            registry.submitted(&_submission)?;
            prepass.submitted(&_submission);
        }
        if gpu.errors.is_lost() {
            return Ok(());
        }
        window.window.pre_present_notify();
        gpu.queue.present(frame);
        window.texture_revision = host.rendering.uploads.revision();
        host.driver.note_presented(Instant::now(), id, surface);
        ui.frame_stats = stats;
        if suboptimal {
            window.refresh_surface(gpu);
        }
        if redraw_after_frame(ui, redraw, result) || continuous {
            window.request_redraw();
        }
        self.finish_window_frame(
            event_loop,
            id,
            surface,
            siblings,
            PresentedFrame::Wgpu(stats),
        );
        Ok(())
    }

    #[cfg(feature = "backend-cpu")]
    fn redraw_cpu(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        admitted: Option<AdmittedWindowFrame>,
        commands: &mut Vec<HostCommand>,
    ) -> Result<(), HostError> {
        if id == HostWindowId::PRIMARY && self.session.dock.is_some() {
            return self.redraw_dock_cpu(event_loop, commands);
        }
        let host = &mut self.session;
        let (Some(window), Some(cpu)) = (
            live_window(&mut host.windows, id),
            host.rendering.cpu.as_mut(),
        ) else {
            return Ok(());
        };
        window.sim_frame_at = None;
        let size = window.coordinates.pixels;
        let clear_color = window.options.clear_color;
        let Some(AdmittedWindowFrame {
            surface,
            mut input,
            clock,
        }) = admitted
        else {
            let frame = PresentFrame {
                list: &DrawList::new(),
                size,
                scale_factor: window.coordinates.scale() as f32,
                damage: DamageRegion::EMPTY,
                fonts: &host.text,
            };
            window.cpu.as_mut().expect("CPU window presenter").present(
                cpu,
                None,
                clear_color,
                frame,
                || true,
            )?;
            window.reveal_on_present();
            return Ok(());
        };
        let (ui, _) = host
            .surfaces
            .get_mut(&surface)
            .ok_or(HostError::MissingSurface(surface))?;
        let revision = ui.store.value_revision();
        let FrameRequests { redraw, siblings } =
            self.app
                .before_cpu_frame(surface, ui, cpu, input, &mut host.text);
        ui.request_publication_after(revision);
        ui.paint_cache.enable_damage_tracking();
        let result = step_window_frame(
            window,
            surface,
            ui,
            &mut self.app,
            &mut host.text,
            (&mut input, clock),
        )?;
        cpu.sync_uploads(&host.rendering.uploads)?;
        let frame = PresentFrame {
            list: &ui.list,
            size,
            scale_factor: input.scale_factor(),
            damage: cpu_frame_damage(ui, result, input.force_extract || window.pending.is_some()),
            fonts: &host.text,
        };
        let stats = window.cpu.as_mut().expect("CPU window presenter").present(
            cpu,
            Some(ui.paint_identity(surface)),
            clear_color,
            frame,
            || true,
        )?;
        if stats.is_some() {
            window.texture_revision = host.rendering.uploads.revision();
            host.driver.note_presented(Instant::now(), id, surface);
        }
        schedule_cpu_sim(
            window,
            host.driver
                .continues(surface, false, self.app.sim_clock_active(surface)),
        );
        if redraw_after_frame(ui, redraw, result) {
            window.request_redraw();
        }
        self.finish_window_frame(
            event_loop,
            id,
            surface,
            siblings,
            PresentedFrame::Cpu(stats),
        );
        Ok(())
    }

    #[cfg(feature = "backend-cpu")]
    fn redraw_dock_cpu(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        commands: &mut Vec<HostCommand>,
    ) -> Result<(), HostError> {
        self.redraw_dock(event_loop, |host, app, display| {
            let window = host
                .windows
                .get_mut(&HostWindowId::PRIMARY)
                .ok_or(HostError::WindowUnavailable(HostWindowId::PRIMARY))?;
            let dock = host.dock.as_mut().ok_or(HostError::Dock)?;
            let cpu = host
                .rendering
                .cpu
                .as_mut()
                .ok_or(HostError::BackendUnavailable)?;
            window.sim_frame_at = None;
            let mut continuous = false;
            let siblings = compose_dock(
                dock,
                display,
                window,
                (&mut host.surfaces, app),
                &mut host.text,
                &mut RedrawActions {
                    services: (
                        &mut host.clipboard,
                        &mut host.on_action,
                        &mut host.rendering.uploads,
                    )
                        .into(),
                    commands,
                },
                |app, surface, ui, input, text| {
                    continuous |=
                        host.driver
                            .continues(surface, false, app.sim_clock_active(surface));
                    Ok(app.before_cpu_frame(surface, ui, cpu, input, text))
                },
            )?;
            cpu.sync_uploads(&host.rendering.uploads)?;
            let frame = PresentFrame {
                list: &dock.list,
                size: window.coordinates.pixels,
                scale_factor: window.coordinates.scale() as f32,
                damage: DamageRegion::FULL,
                fonts: &host.text,
            };
            let stats = window.cpu.as_mut().expect("CPU window presenter").present(
                cpu,
                None,
                window.options.clear_color,
                frame,
                || true,
            )?;
            schedule_cpu_sim(window, continuous);
            if stats.is_some() {
                window.texture_revision = host.rendering.uploads.revision();
                host.driver.note_presented(
                    Instant::now(),
                    HostWindowId::PRIMARY,
                    window.active.unwrap_or(SurfaceId::ROOT),
                );
            }
            Ok(stats.map(|stats| (PresentedFrame::Cpu(Some(stats)), siblings)))
        })
    }

    #[cfg(feature = "backend-wgpu")]
    fn redraw_dock_gpu(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        frame: wgpu::SurfaceTexture,
        suboptimal: bool,
        commands: &mut Vec<HostCommand>,
    ) -> Result<(), HostError> {
        self.redraw_dock(event_loop, |host, app, display| {
            let window = host
                .windows
                .get_mut(&HostWindowId::PRIMARY)
                .ok_or(HostError::WindowUnavailable(HostWindowId::PRIMARY))?;
            let dock = host.dock.as_mut().ok_or(HostError::Dock)?;
            let gpu = host
                .rendering
                .gpu
                .as_mut()
                .ok_or(HostError::BackendUnavailable)?;
            let screen = window.coordinates.surface();
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let validation = Some(gpu.device.push_error_scope(wgpu::ErrorFilter::Validation));
            #[cfg(feature = "vello")]
            let mut validation = validation;
            #[cfg(feature = "vello")]
            let mut prepass = host
                .rendering
                .vectors
                .get_or_insert_with(|| fret_wgpu::VelloLayerRenderer::new(&gpu.device, &gpu.queue))
                .begin_prepass();
            let mut continuous = false;
            let siblings = compose_dock(
                dock,
                display,
                window,
                (&mut host.surfaces, app),
                &mut host.text,
                &mut RedrawActions {
                    services: (
                        &mut host.clipboard,
                        &mut host.on_action,
                        &mut host.rendering.uploads,
                    )
                        .into(),
                    commands,
                },
                |app, surface, ui, input, text| {
                    continuous |=
                        host.driver
                            .continues(surface, false, app.sim_clock_active(surface));
                    let requests = app.before_frame(surface, ui, gpu, &mut encoder, input, text);
                    #[cfg(feature = "vello")]
                    app.vector_frame(
                        surface,
                        ui,
                        VectorFrame::new(&mut prepass, &mut encoder, input.render_surface())
                            .with_validation(&gpu.device, &mut validation),
                    )?;
                    Ok(requests)
                },
            )?;
            if gpu.errors.is_lost() {
                return Ok(None);
            }
            gpu.sync_uploads(&host.rendering.uploads)?;
            #[cfg(feature = "vello")]
            let mut registry = gpu.renderer.texture_transaction();
            #[cfg(feature = "vello")]
            let prepass = prepass.stage_registry(|layer, desc| {
                registry.stage(fret_render::TextureId(layer.0), desc)
            })?;
            #[cfg(feature = "vello")]
            let renderer = &mut registry;
            #[cfg(not(feature = "vello"))]
            let renderer = &mut gpu.renderer;
            let graphics = window.gpu.as_mut().expect("acquired window surface");
            let target = PassTargetKey::new(graphics.config.format);
            renderer.prepare_with_resolver(
                &mut graphics.pass,
                &gpu.queue,
                &dock.list,
                target,
                screen,
                &host.text,
            )?;
            window.compositor_frame.placements.clear();
            graphics.record(
                renderer,
                &mut encoder,
                &frame.texture,
                host.rendering.slots.same_pass_callback(
                    |id| dock.slot_placements.get(id as usize).copied(),
                    target,
                    graphics.paper_white,
                    (&gpu.device, &gpu.queue),
                    &mut window.compositor_frame.placements,
                    |surface| continuous |= host.driver.continues(surface, true, false),
                ),
            )?;
            let stats = recorded_frame(&graphics.pass, &mut continuous);
            let _submission = gpu.submissions.submit(&gpu.queue, encoder.finish());
            if !validate_submission(&gpu.errors, || {
                validation
                    .and_then(|scope| pollster::block_on(scope.pop()))
                    .map(gpu_error)
            })? {
                return Ok(None);
            }
            #[cfg(feature = "vello")]
            {
                registry.submitted(&_submission)?;
                prepass.submitted(&_submission);
            }
            if gpu.errors.is_lost() {
                return Ok(None);
            }
            window.window.pre_present_notify();
            gpu.queue.present(frame);
            window.texture_revision = host.rendering.uploads.revision();
            host.driver.note_presented(
                Instant::now(),
                HostWindowId::PRIMARY,
                window.active.unwrap_or(SurfaceId::ROOT),
            );
            if continuous {
                window.request_redraw();
            }
            if suboptimal {
                window.refresh_surface(gpu);
            }
            Ok(Some((PresentedFrame::Wgpu(stats), siblings)))
        })
    }

    fn redraw_dock(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        render: impl FnOnce(
            &mut super::super::HostSession,
            &mut A,
            &SolvedSurface,
        ) -> Result<Option<(PresentedFrame, Vec<SurfaceId>)>, HostError>,
    ) -> Result<(), HostError> {
        let id = HostWindowId::PRIMARY;
        let previous_document = self.session.active_document_context();
        let host = &mut self.session;
        let window = host
            .windows
            .get_mut(&id)
            .ok_or(HostError::WindowUnavailable(id))?;
        let mapping = window.coordinates.mapping();
        let dock = host.dock.as_mut().ok_or(HostError::Dock)?;
        let solved = dock.prepare(
            &self.app,
            &mut host.text,
            mapping.logical_size(),
            mapping.scale(),
        )?;
        let result = render(host, &mut self.app, &solved);
        let Some((stats, siblings)) = result? else {
            return Ok(());
        };
        let dock = self.session.dock.as_mut().ok_or(HostError::Dock)?;
        dock.commit_presentation(solved.clone(), mapping);
        self.session
            .windows
            .get_mut(&id)
            .ok_or(HostError::WindowUnavailable(id))?
            .dock_mapping = Some(mapping);
        self.commit_dock_focus(event_loop)?;
        self.session
            .windows
            .get_mut(&id)
            .expect("presented dock window")
            .reveal_on_present();
        self.app.dock_presented(id, &solved);
        let dock = self.session.dock.as_mut().expect("presented dock");
        for surface in std::mem::take(&mut dock.closing) {
            let dock = self.session.dock.as_mut().expect("presented dock");
            let item = dock.item(surface);
            if !dock.is_item_open(item) {
                dock.titles
                    .remove(&mut self.session.text, dockspace::TabKey::Item(item));
                self.cancel_pane_captures(event_loop, surface);
                self.destroy_surface(event_loop, surface);
            }
        }
        self.publish_document_change(previous_document);
        self.publish_dock_accessibility(Instant::now());
        if let Some(surface) = self.session.windows[&id].active {
            self.finish_window_frame(event_loop, id, surface, siblings, stats);
        } else {
            #[cfg(feature = "backend-wgpu")]
            if let Some(window) = live_window(&mut self.session.windows, id) {
                window.clear_compositor_layers(id, &mut self.app);
            }
        }
        Ok(())
    }

    fn commit_dock_focus(&mut self, event_loop: &dyn ActiveEventLoop) -> Result<(), HostError> {
        let id = HostWindowId::PRIMARY;
        let modal_pane = self.session.dock_modal_pane();
        let host = &mut self.session;
        let dock = host.dock.as_mut().ok_or(HostError::Dock)?;
        let window = &host.windows[&id];
        let previous = window.active;
        let requested_pane = dock.presented_focus_request();
        dock.pending_focus = None;
        let available = |surface| dock.placement(surface).is_some();
        let active = if modal_pane.is_some() {
            modal_pane
        } else {
            requested_pane
                .or(previous.filter(|&surface| available(surface)))
                .or_else(|| {
                    dock.presented
                        .as_ref()?
                        .surface
                        .panes()
                        .first()
                        .map(|pane| dock.surface(pane.item))
                })
        };
        self.change_dock_focus(event_loop, active);
        Ok(())
    }

    pub(super) fn change_dock_focus(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        target: Option<SurfaceId>,
    ) {
        let id = HostWindowId::PRIMARY;
        let host = &mut self.session;
        let placement = target.and_then(|surface| host.dock.as_ref()?.placement(surface));
        let Some(window) = live_window(&mut host.windows, id) else {
            return;
        };
        if window.active == target {
            if placement.is_some() || target.is_none() {
                window.pane_placement = placement;
            }
            return;
        }
        let previous = window.show(target, &mut host.surfaces, Instant::now());
        window.pane_placement = placement;
        if let Some(previous) = previous {
            if let Some(target) = target {
                window.trackpad.pane_switched(previous, target);
            }
            self.blur_dock_pane(event_loop, previous);
            self.settle_surface_drag(event_loop, previous);
        }
        if let Some(surface) = target {
            self.record_document(id, surface);
            self.sync_window_input(event_loop, id);
        }
    }

    fn publish_dock_accessibility(&mut self, now: Instant) {
        let host = &mut self.session;
        let Some(dock) = &mut host.dock else {
            return;
        };
        dock.a11y.next_scroll_update = None;
        let Some(window) = live_window(&mut host.windows, HostWindowId::PRIMARY) else {
            return;
        };
        if !dock.a11y.active
            || !dock
                .presented
                .as_ref()
                .is_some_and(|frame| frame.surface.matches(&dock.dock))
        {
            return;
        }
        let Some(frame) = dock.presented.as_ref() else {
            return;
        };
        let panes: Vec<_> = frame
            .surface
            .panes()
            .iter()
            .map(|&pane| (dock.surface(pane.item), pane))
            .collect();
        dock.a11y.publish_with_chrome(
            (
                &panes,
                Some(super::super::docking::DockA11yChrome {
                    surface: &frame.surface,
                    dock: &dock.dock,
                    bindings: &dock.bindings,
                }),
            ),
            window.active.filter(|_| window.has_focus()),
            window.input_mapping(),
            (&mut host.surfaces, &mut host.text, &mut self.app),
            now,
            |update| window.accesskit.update_if_active(|| update),
        );
    }

    fn finish_window_frame(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        siblings: Vec<SurfaceId>,
        presentation: PresentedFrame,
    ) {
        #[cfg(feature = "backend-cpu")]
        if matches!(presentation, PresentedFrame::Cpu(None))
            && self
                .session
                .windows
                .get(&id)
                .is_some_and(|window| window.pending == Some(surface))
        {
            // A staged window needs a presented frame before taking ownership of a pane.
            return;
        }
        if !finish_presentation(
            self,
            |driver| driver.settle_frame(event_loop, id, surface),
            |driver| {
                let (_, active, ui, _) = driver.session.active_mut(id)?;
                (active == surface)
                    .then(|| ui.tree.take_pointer_lock_request())
                    .flatten()
            },
            |driver, response| {
                let applied = if let Some((window, _, ui, _)) = driver.session.active_mut(id) {
                    apply_input_lock(
                        &ui.tree,
                        response.pointer_lock,
                        window.scrub_press,
                        |lock, hide, fallback| window.pointer_lock(lock, hide, fallback),
                    )
                } else {
                    true
                };
                if !applied {
                    driver.dispatch(
                        event_loop,
                        id,
                        MOUSE_CANCEL.with_origin(fret_core::InputOrigin::Programmatic),
                    );
                }
            },
        ) {
            return;
        }
        #[cfg(feature = "backend-wgpu")]
        if matches!(presentation, PresentedFrame::Wgpu(_))
            && let Some(window) = live_window(&mut self.session.windows, id)
        {
            window.publish_compositor_layers(id, &mut self.app);
        }
        if (id != HostWindowId::PRIMARY || self.session.dock.is_none())
            && let Some(window) = live_window(&mut self.session.windows, id)
        {
            window.semantic_flush = false;
            let ui = window.active_surface(&mut self.session.surfaces);
            window.publish_accessibility(ui, &mut self.app, &mut self.session.text, Instant::now());
        }
        self.sync_popups(event_loop, id);
        #[cfg(any(feature = "backend-cpu", feature = "backend-wgpu"))]
        let mut commands = match presentation {
            #[cfg(feature = "backend-wgpu")]
            PresentedFrame::Wgpu(stats) => self.app.presented(surface, id, stats),
            #[cfg(feature = "backend-cpu")]
            PresentedFrame::Cpu(Some(stats)) => self.app.cpu_presented(surface, id, stats),
            #[cfg(feature = "backend-cpu")]
            PresentedFrame::Cpu(None) => Vec::new(),
        };
        #[cfg(not(any(feature = "backend-cpu", feature = "backend-wgpu")))]
        let _ = (siblings, presentation);
        #[cfg(any(feature = "backend-cpu", feature = "backend-wgpu"))]
        commands.extend(
            siblings
                .into_iter()
                .filter(|sibling| *sibling != surface)
                .map(super::super::HostCommand::Redraw),
        );
        #[cfg(any(feature = "backend-cpu", feature = "backend-wgpu"))]
        self.commands(event_loop, commands);
    }

    pub(super) fn finish_retirement(&mut self, id: HostWindowId) {
        if let Some(window) = self
            .session
            .windows
            .remove_entry(&id)
            .map(|(_, window)| window)
        {
            self.session.native.remove(&window.window.id());
            #[cfg(feature = "backend-wgpu")]
            let window = {
                let mut window = window;
                window.clear_compositor_layers(id, &mut self.app);
                window
            };
            drop(window);
            if let Some(dock) = &mut self.session.dock {
                dock.native.windows.remove(&id);
            }
            #[cfg(feature = "backend-wgpu")]
            if let Some(gpu) = self
                .session
                .rendering
                .gpu
                .as_mut()
                .filter(|gpu| !gpu.errors.is_lost())
            {
                gpu.renderer.reclaim_unused_glyph_pages();
            }
        }
    }

    #[cfg(feature = "backend-wgpu")]
    pub(super) fn gpu_error(&mut self, error: &str) {
        for (&id, window) in &self.session.windows {
            if !window.retiring {
                self.app.on_error(id, error);
            }
        }
    }

    #[cfg(feature = "backend-wgpu")]
    pub(in crate::session) fn recover_gpu(&mut self, now: Instant) -> Result<(), HostError> {
        if self.session.rendering.gpu_suspended {
            return Ok(());
        }
        if self.gpu_recovery.deadline().is_none()
            && let Some(device) = self.session.lost_gpu().cloned()
        {
            for (&id, window) in &mut self.session.windows {
                window.clear_compositor_layers(id, &mut self.app);
            }
            let retirements: Vec<_> = self
                .session
                .windows
                .iter()
                .filter_map(|(&id, window)| window.retiring.then_some(id))
                .collect();
            for ticket in retirements {
                self.finish_retirement(ticket);
            }
            if self.session.exiting {
                return Ok(());
            }
            self.app.purge_gpu_resources();
            let reason = device.latest();
            let reason = reason.as_deref().unwrap_or("device lost");
            self.gpu_recovery.begin(device, now, reason)?;
        }
        if self.session.exiting {
            return Ok(());
        }
        let Some(device) = self.gpu_recovery.take_due(now) else {
            return Ok(());
        };
        match self.session.recover_gpu(&mut self.app, &device) {
            Ok(()) => self.gpu_recovery.recovered(Instant::now()),
            Err(error) => {
                let reason = error.to_string();
                let device = self
                    .session
                    .rendering
                    .recovery_observer
                    .take()
                    .filter(|candidate| candidate.is_lost())
                    .unwrap_or(device);
                self.gpu_recovery
                    .schedule(device, Instant::now(), &reason)?;
            }
        }
        Ok(())
    }

    pub(super) fn wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.flush_mouse_motion(event_loop);
        self.flush_dock_desktop_motion(event_loop);
        let now = Instant::now();
        let raw_release_wait = self.flush_native_releases(event_loop, now);
        self.retire_blocked_scrolls(event_loop, now);
        self.expire_dock_scroll(event_loop, now);
        if let Some(dock) = &mut self.session.dock
            && dock
                .input
                .poll_timers(&mut dock.dock, dock.input_clock.elapsed())
        {
            self.request_dock_redraw();
        }
        self.run_dock_effects(event_loop, Vec::new());
        // A popup can gain focus in the same event batch that its owner loses it.
        // Use native focus here even if the app intercepted the focus event.
        if std::mem::take(&mut self.check_popup_lifetimes) {
            self.dismiss_inactive_popups(event_loop);
        }
        let hovering_files = self.dispatch_file_batch(event_loop);
        self.settle_native_drags(event_loop);
        self.drain_transferred_drag_events(event_loop);
        let modal = self.session.modal_input_lock();
        if modal.is_some()
            && (self.session.dock_modal_pane().is_some()
                || self.session.modal_blocks_window(HostWindowId::PRIMARY))
        {
            let _ = self.cancel_dock_pointer(event_loop, HostWindowId::PRIMARY);
        }
        let blocked_ime: Vec<_> = self
            .session
            .windows
            .iter()
            .filter_map(|(&id, window)| {
                (!self.session.popup_route_is_live(id)
                    || modal
                        .is_some_and(|lock| lock.blocks_target(&self.session, id, window.active)))
                .then_some(id)
            })
            .collect();
        let now = Instant::now();
        if self
            .session
            .dock
            .as_ref()
            .is_some_and(|dock| dock.a11y.next_scroll_update.is_some())
        {
            self.publish_dock_accessibility(now);
        }
        let host = &mut self.session;
        let mut a11y_deadline = host
            .dock
            .as_ref()
            .and_then(|dock| dock.a11y.next_scroll_update);
        for (&id, window) in &mut host.windows {
            if !(window.retiring || id == HostWindowId::PRIMARY && host.dock.is_some()) {
                let next = flush_window_semantics(
                    id,
                    window,
                    &mut host.surfaces,
                    &mut self.app,
                    &mut host.text,
                    now,
                );
                a11y_deadline = a11y_deadline.into_iter().chain(next).min();
            }
            let ui = window
                .active
                .and_then(|surface| host.surfaces.get_mut(&surface).map(|(ui, _)| ui.as_mut()));
            if blocked_ime.contains(&id) {
                window.retire_ime_session(ui);
            } else {
                window.validate_ime_session(ui);
            }
            window.finish_ime_event_batch();
        }
        #[cfg(feature = "backend-wgpu")]
        if let Some(gpu) = self
            .session
            .rendering
            .gpu
            .as_ref()
            .filter(|gpu| !gpu.errors.is_lost())
        {
            let _ = gpu.device.poll(wgpu::PollType::Poll);
        }
        #[cfg(feature = "backend-wgpu")]
        if let Err(error) = self.recover_gpu(Instant::now()) {
            self.gpu_error(&error.to_string());
            self.session.fatal = Some(error);
            self.force_shutdown(event_loop);
        }
        if self.session.exiting
            && (self.session.windows.is_empty()
                || self
                    .session
                    .shutdown_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline))
        {
            event_loop.exit();
            return;
        }
        let draining = self.session.windows.values().any(|window| window.retiring);
        let interval = if draining {
            Some(4)
        } else if hovering_files {
            Some(16)
        } else {
            None
        };
        let now = Instant::now();
        #[cfg(feature = "backend-wgpu")]
        let gpu_retry = self
            .gpu_recovery
            .deadline()
            .filter(|_| !self.session.exiting && !self.session.rendering.gpu_suspended);
        #[cfg(not(feature = "backend-wgpu"))]
        let gpu_retry = None;
        let dock_scroll = self.session.dock.as_ref().and_then(|dock| {
            self.session
                .drag
                .native
                .instant_at(dock.scroll.deadline_ns()?)
        });
        let dock_timer = self.session.dock.as_ref().and_then(|dock| {
            dock.dock
                .next_timer_deadline()
                .map(|due| dock.input_clock + due)
        });
        let raw_release_deadline = match raw_release_wait {
            RawReleaseWait::Until(due) => Some(due),
            RawReleaseWait::None | RawReleaseWait::Poll => None,
        };
        let mut deadline = interval
            .map(|ms| now + Duration::from_millis(ms))
            .into_iter()
            .chain(gpu_retry)
            .chain(dock_scroll)
            .chain(dock_timer)
            .chain(a11y_deadline)
            .chain(raw_release_deadline)
            .chain(self.session.shutdown_deadline)
            .min();
        let modal = self.session.modal_input_lock();
        if modal.is_some()
            && (self.session.dock_modal_pane().is_some()
                || self.session.modal_blocks_window(HostWindowId::PRIMARY))
        {
            let _ = self.cancel_dock_pointer(event_loop, HostWindowId::PRIMARY);
        }
        let host = &mut self.session;
        let mut expired_shortcuts = Vec::new();
        for (&id, window) in &host.windows {
            if window.retiring
                || modal.is_some_and(|lock| lock.blocks_target(host, id, window.active))
            {
                continue;
            }
            let Some((_, ui)) = window.active_surface(&mut host.surfaces) else {
                continue;
            };
            if ui.shortcut_deadline().is_some_and(|due| due <= now) {
                expired_shortcuts.push(id);
            } else {
                if ui.advance_shortcut_clock(now) {
                    window.request_redraw();
                }
                deadline = deadline.into_iter().chain(ui.shortcut_deadline()).min();
            }
        }
        for (&id, window) in &mut host.windows {
            if window.retiring
                || window.occluded
                || window.coordinates.pixels.contains(&0)
                || window.window.is_minimized() == Some(true)
            {
                continue;
            }
            let surface = |id| host.surfaces.get(&id).map(|(ui, _)| ui.as_ref());
            let (timer_due, timer_deadline) = if id == HostWindowId::PRIMARY
                && let Some(dock) = &host.dock
            {
                let visible = dock
                    .presented
                    .iter()
                    .flat_map(|frame| frame.surface.panes());
                control_timer_redraw(
                    visible.filter_map(|pane| surface(dock.surface(pane.item))),
                    now,
                )
            } else {
                control_timer_redraw(window.pending.or(window.active).and_then(surface), now)
            };
            let (caret_changed, caret_deadline) = window
                .active_surface(&mut host.surfaces)
                .map_or((false, None), |(_, ui)| {
                    window.caret_clock.tick_for_wait(ui, now)
                });
            if timer_due || caret_changed {
                window.request_redraw();
            }
            #[cfg(feature = "backend-cpu")]
            if let Some(sim) = window.sim_frame_at {
                if sim <= now {
                    window.sim_frame_at = None;
                    window.request_redraw();
                } else {
                    deadline = deadline.into_iter().chain(Some(sim)).min();
                }
            }
            deadline = deadline
                .into_iter()
                .chain(window.redraw_before(now, timer_deadline))
                .chain(window.redraw_before(now, caret_deadline))
                .min();
        }
        for id in expired_shortcuts {
            self.advance_window_shortcut_clock(event_loop, id, now);
            if !self.session.modal_blocks_target(id, None)
                && let Some((_, _, ui, _)) = self.session.active_mut(id)
            {
                deadline = deadline.into_iter().chain(ui.shortcut_deadline()).min();
            }
        }
        if raw_release_wait == RawReleaseWait::Poll {
            event_loop.set_control_flow(ControlFlow::Poll);
        } else {
            super::super::window::wait_until(event_loop, now, deadline);
        }
    }
}

#[cfg(feature = "backend-wgpu")]
fn present_clear(
    window: &super::super::window::NativeWindow,
    gpu: &mut super::super::SharedGpuContext,
    frame: wgpu::SurfaceTexture,
    clear_color: wgpu::Color,
) {
    let view = frame.texture.create_view(&Default::default());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear_color),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    }));
    gpu.submissions.submit(&gpu.queue, encoder.finish());
    window.window.pre_present_notify();
    gpu.queue.present(frame);
}

#[cfg(all(test, feature = "backend-wgpu"))]
#[path = "../../../tests/support/native_gpu_submission.rs"]
mod native_gpu_submission;

#[cfg(test)]
#[path = "../../../tests/support/native_frame.rs"]
mod native_frame;

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        GamepadRepeatSettings, InputEvent, NavDirection, NodeKind, NodeStyle, SeatId, UiTree,
    };

    #[test]
    fn native_redraw_schedules_a_core_only_one_shot_deadline() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let start = ui.clock.instant_at(Duration::ZERO).unwrap();
        ui.tree.sample_frame_time(0);
        let _ = ui.tree.dispatch(
            root,
            InputEvent::GamepadNavigationHold {
                seat: SeatId::PRIMARY,
                direction: Some(NavDirection::Right),
            },
            Default::default(),
        );
        let _ = ui.tree.tick_animations(0.0);
        let due = start + GamepadRepeatSettings::default().initial_delay;

        assert_eq!(ui.control_timer_deadline(start), None);
        assert_eq!(ui.next_deadline(start), Some(due));
        assert_eq!(control_timer_redraw([&ui], start), (false, Some(due)));
        assert_eq!(control_timer_redraw([&ui], due), (true, None));
    }
}
