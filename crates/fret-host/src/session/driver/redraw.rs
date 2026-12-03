//! Frame processing, presentation, GPU recovery and idle scheduling.

use std::time::{Duration, Instant};

use fret_core::text::TextLayoutCache;
use fret_core::{InputResponse, PointerButton, input::PointerPhase};
use fret_data::frame::{SurfaceFrameInput, SurfaceFrameResult};
#[cfg(feature = "backend-cpu")]
use fret_render::{DamageRegion, DrawList};
use fret_wgpu::{FrameStats, PassTargetKey};
use winit::event_loop::{ActiveEventLoop, ControlFlow};

#[cfg(feature = "vello")]
use super::super::gpu::VectorFrame;
use super::super::gpu::gpu_error;
use super::super::window::{NativeWindow, WindowGpu, live_window, native_drop_target};
use super::super::{
    DeviceErrorState, FrameRequests, HostApp, HostError, HostedSurface, RedrawPolicy,
    SurfacePaintIdentity, Surfaces, restore_surface,
};
use super::Driver;
use super::drag::{ActiveDrag, Drag};
use super::input::redraw_after_input;
#[cfg(feature = "backend-cpu")]
use crate::cpu::PresentFrame;
use crate::dock::{HandoffPolicy, HostWindowId, PresentationOutcome, RetirementTicket, SurfaceId};

enum PresentedFrame {
    Wgpu(FrameStats),
    #[cfg(feature = "backend-cpu")]
    Cpu(Option<fret_cpu::CpuFrameStats>),
}

fn begin_window_frame(
    window: &mut NativeWindow,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
) -> Result<SurfaceFrameInput, HostError> {
    let now = Instant::now();
    let _ = ui.tree.take_anim_frame_request();
    let dt = window
        .frame
        .replace(now)
        .map_or(0.0, |then| (now - then).as_secs_f32().min(0.1));
    // The source window owns the clock until a pending presentation is accepted.
    if window.active == Some(surface) {
        window.caret_clock.tick(ui, now);
    }
    let mut input = window.frame_input(ui, dt);
    window.sync_surface_environment(surface, ui, app, &mut input);
    input.force_extract = window.extracted != Some(ui.paint_identity(surface));
    if input.force_extract && window.popup.is_none() {
        ui.flush_mounts_with_app(surface, text, app)?;
        ui.layout_with_app(surface, input, text, app);
    }
    Ok(input)
}

fn step_window_frame(
    window: &mut NativeWindow,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
    input: &mut SurfaceFrameInput,
) -> Result<SurfaceFrameResult, HostError> {
    let result = step_surface_frame(&mut window.extracted, surface, ui, app, text, input)?;
    window.set_ui_cursor(ui.cursor_with_app(surface, app));
    Ok(result)
}

fn step_surface_frame(
    extracted: &mut Option<SurfacePaintIdentity>,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
    input: &mut SurfaceFrameInput,
) -> Result<SurfaceFrameResult, HostError> {
    // The application's before-frame hook can replace the tree or root.
    let identity = ui.paint_identity(surface);
    input.force_extract |= *extracted != Some(identity);
    let result = ui.step_with_app(surface, *input, text, app)?;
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
}

fn flush_active_semantics<'ui>(
    active: Option<(SurfaceId, &'ui mut HostedSurface)>,
    pending: &mut bool,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
) -> Result<(Option<&'ui mut HostedSurface>, bool), HostError> {
    let Some((surface, ui)) = active else {
        return Ok((None, false));
    };
    let redraw = if *pending {
        ui.flush_mounts_with_app(surface, text, app)?;
        *pending = false;
        redraw_after_input(&ui.tree, false)
    } else {
        false
    };
    Ok((Some(ui), redraw))
}

fn flush_window_semantics(
    id: HostWindowId,
    window: &mut NativeWindow,
    surfaces: &mut Surfaces,
    app: &mut impl HostApp,
    text: &mut TextLayoutCache,
) -> bool {
    let active = window.active_surface(surfaces);
    let (ui, redraw) = match flush_active_semantics(active, &mut window.semantic_flush, app, text) {
        Ok(update) => update,
        Err(error) => {
            app.on_error(id, &error.to_string());
            return false;
        }
    };
    if redraw {
        window.window.request_redraw();
    }
    window.publish_accessibility(ui, text);
    true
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
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
    ) -> bool {
        let pending = self
            .session
            .windows
            .get_mut(&id)
            .and_then(|window| window.pending.take_if(|(target, _)| *target == surface));
        let Some((_, ticket)) = pending else {
            return true;
        };
        let moved = ticket.and_then(|ticket| {
            self.session
                .drag
                .settle_dock(&mut self.session.dock, ticket, true)
        });
        if ticket.is_some() && !matches!(moved, Some((PresentationOutcome::Presented { .. }, _))) {
            self.discard_frame(event_loop, id, surface);
            return false;
        }
        self.session.dock.activate(id, surface);
        self.publish_document_context();
        if self.session.windows[&id].active != Some(surface) {
            self.session.clear_drag(event_loop, Some(id));
        }
        let now = Instant::now();
        let previous = self
            .session
            .windows
            .get_mut(&id)
            .expect("presented window")
            .show(Some(surface), &mut self.session.surfaces, now);
        let mut sources = Vec::new();
        let mut transferred = Vec::new();
        if let Some((PresentationOutcome::Presented { .. }, handoffs)) = moved {
            for handoff in handoffs {
                if handoff.policy == HandoffPolicy::KeepComposition {
                    continue;
                }
                let source = handoff.source;
                let moving = handoff.surface;
                let host = &mut self.session;
                let retained_drag = if host.drag.attached_to(source)
                    && host.drag.is_transferable()
                    && host
                        .windows
                        .get(&source)
                        .is_some_and(|window| window.active == Some(moving))
                {
                    let window = &host.windows[&source];
                    let point = window.cursor.and_then(|cursor| window.point(cursor));
                    point.and_then(|point| {
                        let (ui, _) = host.surfaces.get_mut(&moving)?;
                        Some((ui.tree.take_drag_session()?, point))
                    })
                } else {
                    None
                };
                if host
                    .windows
                    .get(&source)
                    .is_some_and(|window| window.active == Some(moving))
                {
                    if moving != surface
                        || host.drag.attached_to(source) && retained_drag.is_none()
                        || !host.drag.rebind(source, id, moving)
                    {
                        host.clear_drag(event_loop, Some(source));
                    }
                    let window = host.windows.get_mut(&source).expect("presented source");
                    window.show(None, &mut host.surfaces, now);
                    window.extracted = None;
                    window.pending = None;
                    sources.push(source);
                }
                transferred.push((moving, retained_drag));
            }
        }
        let mut commands = Vec::new();
        for (moved, drag) in transferred {
            if let Some((ui, _)) = self.session.surfaces.get_mut(&moved) {
                ui.suspend_for_transfer();
                commands.extend(super::drain_actions(
                    &mut self.app,
                    &mut self.session.clipboard,
                    (id, moved),
                    ui,
                    None,
                    &mut InputResponse::default(),
                    &mut self.session.text,
                ));
                if moved == surface
                    && let Some((drag, point)) = drag
                    && ui.tree.resume_drag_session(ui.root, drag, point).is_err()
                {
                    self.session.clear_drag(event_loop, Some(id));
                }
            }
        }
        if let Some(previous) = previous.filter(|&old| old != surface) {
            commands.extend(self.suspend_tab(event_loop, previous));
        }
        for source in sources {
            let host = &mut self.session;
            let next = host
                .dock
                .surfaces_by_recency(source)
                .find(|&next| restore_surface(&mut self.app, &mut host.surfaces, next));
            if let Some(window) = host.windows.get_mut(&source) {
                window.pending = next.map(|next| (next, None));
                window.window.request_redraw();
            }
            if source != HostWindowId::PRIMARY && host.dock.surfaces(source).next().is_none() {
                host.retire(event_loop, source);
            }
            self.report_layout(source);
            self.sync_popups(event_loop, source);
        }
        if let Some((window, active, ui, _)) = self.session.active_mut(id)
            && active == surface
        {
            if let Some(focus) = ui.focused.take() {
                ui.tree.set_focus(Some(focus));
            }
            if ui.tree.has_dirty_visuals() {
                window.window.request_redraw();
            }
        }
        self.sync_window_input(event_loop, id);
        self.report_layout(id);
        self.commands(event_loop, commands);
        true
    }

    pub(in crate::session) fn drop_frame(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
    ) {
        let host = &mut self.session;
        let Some((surface, ticket)) = host.windows.get_mut(&id).and_then(|w| w.pending.take())
        else {
            return;
        };
        if let Some(ticket) = ticket {
            host.drag.settle_dock(&mut host.dock, ticket, false);
        }
        self.discard_frame(event_loop, id, surface);
    }

    fn discard_frame(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
    ) {
        let host = &mut self.session;
        let blurred_source = host.dock.window(surface).filter(|&source| {
            live_window(&mut host.windows, source).is_some_and(|window| {
                window.active == Some(surface) && std::mem::take(&mut window.transfer_blur)
            })
        });
        for (&key, window) in &mut host.windows {
            if !window.retiring && (key == id || window.active == Some(surface)) {
                window.extracted = None;
                if window.active.is_some() {
                    window.window.request_redraw();
                }
            }
        }
        if !host.dock.is_admitted(id) {
            host.retire(event_loop, id);
        }
        if let Some(source) = blurred_source {
            self.sync_window_input(event_loop, source);
        }
    }

    pub(super) fn cancel_presentation(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        let native = self
            .session
            .dock
            .cancel_presentation(id)
            .map_or(id, |ticket| ticket.target());
        self.drop_frame(event_loop, native);
    }

    pub(super) fn redraw(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
    ) -> Result<(), HostError> {
        self.advance_window_shortcut_clock(event_loop, id, Instant::now());
        if self
            .session
            .windows
            .get(&id)
            .and_then(|window| window.pending?.1)
            .is_some_and(|ticket| self.session.drag.expired_dock(ticket))
        {
            self.drop_frame(event_loop, id);
            return Ok(());
        }
        let host = &mut self.session;
        if let Some(window) = live_window(&mut host.windows, id)
            && !flush_window_semantics(
                id,
                window,
                &mut host.surfaces,
                &mut self.app,
                &mut host.text,
            )
        {
            return Ok(());
        }
        #[cfg(feature = "backend-cpu")]
        let software = self.session.cpu.is_some();
        #[cfg(not(feature = "backend-cpu"))]
        let software = false;
        if !software
            && self
                .session
                .gpu
                .as_ref()
                .is_none_or(|gpu| gpu.errors.is_lost())
        {
            return Ok(());
        }
        if !self.sync_popup(event_loop, id, false) {
            return Ok(());
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return Ok(());
        };
        if window.coordinates.pixels.contains(&0) || window.occluded {
            self.cancel_presentation(event_loop, id);
            return Ok(());
        }
        #[cfg(feature = "backend-cpu")]
        if software {
            return self.redraw_cpu(event_loop, id);
        }
        self.redraw_gpu(event_loop, id)
    }

    fn redraw_gpu(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
    ) -> Result<(), HostError> {
        use wgpu::CurrentSurfaceTexture as Acquire;
        let host = &mut self.session;
        let (Some(window), Some(gpu)) = (live_window(&mut host.windows, id), host.gpu.as_mut())
        else {
            return Ok(());
        };
        let surface = window.pending.map(|(id, _)| id).or(window.active);
        window.configure_surface(gpu);
        let Some(graphics) = &window.gpu else {
            let instance = host.instance.as_ref().expect("active GPU instance");
            let surface = instance
                .create_surface(window.window.clone())
                .map_err(gpu_error)?;
            let size = window.window.inner_size();
            if let Some(graphics) = WindowGpu::new(surface, gpu, size, window.options)? {
                window.install_gpu(graphics, size);
            }
            return Ok(());
        };
        let (frame, suboptimal) = match graphics.surface.get_current_texture() {
            Acquire::Success(frame) => (frame, false),
            Acquire::Suboptimal(frame) => (frame, true),
            Acquire::Timeout => {
                window.window.request_redraw();
                return Ok(());
            }
            Acquire::Occluded => {
                if window.revealed {
                    self.cancel_presentation(event_loop, id);
                } else if window.window.is_visible() != Some(true) {
                    window.window.set_visible(true);
                    window.window.request_redraw();
                }
                return Ok(());
            }
            status @ (Acquire::Outdated | Acquire::Lost) => {
                if gpu.errors.is_lost() {
                    return Ok(());
                }
                if matches!(status, Acquire::Lost) {
                    window.gpu = None;
                    window.window.request_redraw();
                } else {
                    window.refresh_surface(gpu);
                    window.configure_surface(gpu);
                }
                return Ok(());
            }
            Acquire::Validation if gpu.errors.is_lost() => return Ok(()),
            Acquire::Validation => return Err(gpu_error("invalid surface configuration")),
        };
        let Some(surface) = surface else {
            present_clear(window, gpu, frame, graphics.clear_color);
            if suboptimal {
                window.refresh_surface(gpu);
            }
            return Ok(());
        };
        let (ui, _) = host.surfaces.get_mut(&surface).ok_or(HostError::Dock)?;
        let validation = (window.pending.is_some() || !window.revealed)
            .then(|| gpu.device.push_error_scope(wgpu::ErrorFilter::Validation));
        #[cfg(feature = "vello")]
        let mut validation = validation;
        let mut input = begin_window_frame(window, surface, ui, &mut self.app, &mut host.text)?;
        let screen = input.render_surface();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let FrameRequests { redraw, siblings } =
            self.app
                .before_frame(surface, ui, gpu, &mut encoder, input, &mut host.text);
        if gpu.errors.is_lost() {
            return Ok(());
        }
        #[cfg(feature = "vello")]
        let mut prepass = host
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
            &mut input,
        )?;
        let graphics = window.gpu.as_mut().expect("acquired window surface");
        let target = PassTargetKey::new(graphics.config.format);
        #[cfg(feature = "devtools")]
        let inspector_trace = ui.inspector_wants_batch_trace();
        #[cfg(not(feature = "devtools"))]
        let inspector_trace = false;
        let app_trace = self.app.wants_batch_trace(surface);
        ui.frame_stats = if inspector_trace || app_trace {
            let (stats, mut trace) = renderer.prepare_with_trace(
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
            stats
        } else {
            renderer.prepare_with_resolver(
                &mut graphics.pass,
                &gpu.queue,
                &ui.list,
                target,
                screen,
                &host.text,
            )?
        };
        let extent = [frame.texture.width(), frame.texture.height()];
        let clear_color = graphics.clear_color;
        renderer.prepare_layers(
            &mut graphics.pass,
            &mut encoder,
            extent,
            fret_wgpu::BackdropSource::Clear(clear_color),
        )?;
        let view = frame.texture.create_view(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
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
            });
            renderer.render_screen(
                &graphics.pass,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, extent),
            )?;
        }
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
        if window
            .pending
            .and_then(|(_, ticket)| ticket)
            .is_some_and(|ticket| host.drag.expired_dock(ticket))
        {
            drop(frame);
            self.drop_frame(event_loop, id);
            return Ok(());
        }
        window.window.pre_present_notify();
        gpu.queue.present(frame);
        if gpu.errors.is_lost() {
            return Ok(());
        }
        window.reveal_on_present();
        let stats = ui.frame_stats;
        if suboptimal {
            window.refresh_surface(gpu);
        }
        if redraw_after_frame(ui, redraw, result) {
            window.window.request_redraw();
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
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
    ) -> Result<(), HostError> {
        let host = &mut self.session;
        let (Some(window), Some(cpu)) = (live_window(&mut host.windows, id), host.cpu.as_mut())
        else {
            return Ok(());
        };
        let size = window.coordinates.pixels;
        let clear_color = window.options.clear_color;
        let Some(surface) = window.pending.map(|(id, _)| id).or(window.active) else {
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
        let (ui, _) = host.surfaces.get_mut(&surface).ok_or(HostError::Dock)?;
        let mut input = begin_window_frame(window, surface, ui, &mut self.app, &mut host.text)?;
        let FrameRequests { redraw, siblings } =
            self.app
                .before_cpu_frame(surface, ui, cpu, input, &mut host.text);
        ui.paint_cache.enable_damage_tracking();
        let result = step_window_frame(
            window,
            surface,
            ui,
            &mut self.app,
            &mut host.text,
            &mut input,
        )?;
        let frame = PresentFrame {
            list: &ui.list,
            size,
            scale_factor: input.scale_factor(),
            damage: cpu_frame_damage(ui, result, input.force_extract || window.pending.is_some()),
            fonts: &host.text,
        };
        let ticket = window.pending.and_then(|(_, ticket)| ticket);
        let drag = &host.drag;
        let can_present = || !ticket.is_some_and(|ticket| drag.expired_dock(ticket));
        let stats = window.cpu.as_mut().expect("CPU window presenter").present(
            cpu,
            Some(ui.paint_identity(surface)),
            clear_color,
            frame,
            can_present,
        )?;
        if stats.is_none() && !can_present() {
            self.drop_frame(event_loop, id);
            return Ok(());
        }
        if stats.is_some() {
            window.reveal_on_present();
        }
        if redraw_after_frame(ui, redraw, result) {
            window.window.request_redraw();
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

    fn finish_window_frame(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        siblings: Vec<SurfaceId>,
        presentation: PresentedFrame,
    ) {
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
                driver.actions(event_loop, id, None, response);
            },
        ) {
            return;
        }
        if self
            .session
            .active_mut(id)
            .is_some_and(|(_, _, ui, _)| ui.tree.has_input_output())
        {
            self.actions(event_loop, id, None, InputResponse::default());
        }
        self.sync_popups(event_loop, id);
        if let Some((window, _, ui, text)) = self.session.active_mut(id) {
            window.update_ime(ui, text);
        }
        let mut commands = match presentation {
            PresentedFrame::Wgpu(stats) => self.app.presented(surface, id, stats),
            #[cfg(feature = "backend-cpu")]
            PresentedFrame::Cpu(Some(stats)) => self.app.cpu_presented(surface, id, stats),
            #[cfg(feature = "backend-cpu")]
            PresentedFrame::Cpu(None) => Vec::new(),
        };
        commands.extend(
            siblings
                .into_iter()
                .filter(|sibling| *sibling != surface)
                .map(super::super::HostCommand::Redraw),
        );
        self.commands(event_loop, commands);
    }

    pub(super) fn finish_retirement(&mut self, ticket: RetirementTicket) {
        if self.session.dock.acknowledge_retirement(ticket)
            && let Some(window) = self.session.windows.remove(&ticket.window())
        {
            self.session.native.remove(&window.window.id());
            drop(window);
            if let Some(gpu) = self
                .session
                .gpu
                .as_mut()
                .filter(|gpu| !gpu.errors.is_lost())
            {
                gpu.renderer.reclaim_unused_glyph_pages();
            }
        }
    }

    pub(super) fn gpu_error(&mut self, error: &str) {
        for (&id, window) in &self.session.windows {
            if !window.retiring {
                self.app.on_error(id, error);
            }
        }
    }

    pub(in crate::session) fn recover_gpu(&mut self, now: Instant) -> Result<(), HostError> {
        if self.gpu_recovery.deadline().is_none()
            && let Some(device) = self.session.lost_gpu().cloned()
        {
            let retirements: Vec<_> = self.session.dock.retirement_tickets().collect();
            for ticket in retirements {
                self.finish_retirement(ticket);
            }
            if self.session.exiting {
                return Ok(());
            }
            let reason = device.latest();
            let reason = reason.as_deref().unwrap_or("device lost");
            self.gpu_error(reason);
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
                    .recovery_observer
                    .take()
                    .filter(|candidate| candidate.is_lost())
                    .unwrap_or(device);
                self.gpu_recovery
                    .schedule(device, Instant::now(), &reason)?;
                self.gpu_error(&reason);
            }
        }
        Ok(())
    }

    pub(super) fn wait(&mut self, event_loop: &ActiveEventLoop) {
        self.flush_mouse_motion(event_loop);
        // A popup can gain focus in the same event batch that its owner loses it.
        // Use native focus here even if the app intercepted the focus event.
        if std::mem::take(&mut self.check_popup_lifetimes) {
            self.dismiss_inactive_popups(event_loop);
        }
        let hovering_files = self.dispatch_file_batch(event_loop);
        let host = &self.session;
        if host.drag.released
            && let Some(ActiveDrag {
                window: source,
                surface,
                state: Drag::Floating(_),
            }) = host.drag.active
        {
            self.drop_floating(
                event_loop,
                source,
                surface,
                native_drop_target(host, source),
            );
        } else if host.drag.released
            && host.drag.is_transferable()
            && let Some(active) = &host.drag.active
        {
            self.route_transfer(
                event_loop,
                PointerPhase::Up(PointerButton::Primary),
                native_drop_target(host, active.window),
            );
            self.cancel_drag(event_loop);
        } else if host.drag.active.is_some()
            && (host.drag.released
                || !host.drag_has_window()
                || matches!(host.drag.active, Some(ActiveDrag { surface, state: Drag::Attached { .. }, .. })
                    if host.surfaces.get(&surface).is_none_or(|(ui, _)| ui.tree.drag_session().is_none())))
        {
            self.cancel_drag(event_loop);
        }
        self.drain_transferred_drag_events(event_loop);
        let host = &mut self.session;
        for (&id, window) in host
            .windows
            .iter_mut()
            .filter(|(_, window)| !window.retiring)
        {
            flush_window_semantics(
                id,
                window,
                &mut host.surfaces,
                &mut self.app,
                &mut host.text,
            );
        }
        if let Some(gpu) = self
            .session
            .gpu
            .as_ref()
            .filter(|gpu| !gpu.errors.is_lost())
        {
            let _ = gpu.device.poll(wgpu::PollType::Poll);
        }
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
        let gpu_retry = self
            .gpu_recovery
            .deadline()
            .filter(|_| !self.session.exiting);
        let mut deadline = interval
            .map(|ms| now + Duration::from_millis(ms))
            .into_iter()
            .chain(gpu_retry)
            .chain(self.session.shutdown_deadline)
            .min();
        let host = &mut self.session;
        let mut expired_shortcuts = Vec::new();
        for (&id, window) in host
            .windows
            .iter_mut()
            .filter(|(_, window)| !window.retiring)
        {
            let Some((_, ui)) = window.active_surface(&mut host.surfaces) else {
                continue;
            };
            if ui.shortcut_deadline().is_some_and(|due| due <= now) {
                expired_shortcuts.push(id);
            } else {
                if ui.advance_shortcut_clock(now) {
                    window.window.request_redraw();
                }
                deadline = deadline.into_iter().chain(ui.shortcut_deadline()).min();
            }
            if window.occluded
                || window.coordinates.pixels.contains(&0)
                || window.window.is_minimized() == Some(true)
            {
                continue;
            }
            let (changed, caret_deadline) = window.caret_clock.tick_for_wait(ui, now);
            if changed {
                window.window.request_redraw();
            }
            deadline = deadline.into_iter().chain(caret_deadline).min();
        }
        for id in expired_shortcuts {
            self.advance_window_shortcut_clock(event_loop, id, now);
            if let Some((_, _, ui, _)) = self.session.active_mut(id) {
                deadline = deadline.into_iter().chain(ui.shortcut_deadline()).min();
            }
        }
        event_loop.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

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

#[cfg(test)]
#[path = "../../../tests/support/native_gpu_submission.rs"]
mod native_gpu_submission;

#[cfg(test)]
#[path = "../../../tests/support/native_frame.rs"]
mod native_frame;
