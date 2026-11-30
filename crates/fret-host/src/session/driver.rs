use std::time::{Duration, Instant};

use accesskit_winit::WindowEvent as AccessEventKind;
use fret_core::behaviors::KeepLifecycle;
use fret_core::input::{DragKindId, DragSession, PointerPhase as Mouse};
use fret_core::{InputEvent, InputResponse, PointerButton, PointerId};
use fret_render::DrawList;
use fret_wgpu::PassTargetKey;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalPosition;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, Modifiers as NativeModifiers, MouseScrollDelta,
    WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, DeviceEvents};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{WindowAttributes, WindowId};

use super::NativeKey;
#[cfg(feature = "vello")]
use super::gpu::VectorFrame;
use super::gpu::{GpuRecovery, gpu_error};
use super::input::{ime_input, mouse_button, refresh_input_layout, surface_input};
use super::key::input_modifiers;
use super::window::{WindowGpu, live_window, native_drop_target, window_attributes};
use super::{
    DeviceErrorState, HostApp, HostCommand, HostError, HostEvent, HostSession, HostedSurface,
    LockOwner, RedrawPolicy, Surfaces, restore_surface,
};
use crate::a11y::GraftTarget;
use crate::dock::{
    CloseDecision, CloseOutcome, ClosePlan, HostWindowId, PointerPassthroughAck,
    PresentationOutcome, PresentationReceipt, RetirementTicket, SurfaceId, records,
};

const PRIMARY_DEVICE_BUTTON: u32 = if cfg!(target_os = "linux") { 1 } else { 0 };
records! {
    enum Drag { Attached { transferable: bool }, Transfer(DragSession), Floating(SurfaceId) }
    #[derive(Default)]
    pub(super) struct MouseDrag { active: Option<(HostWindowId, Drag)>, released: bool }
    impl MouseDrag {
        fn rebind(&mut self, from: HostWindowId, to: HostWindowId) {
            if let Some((owner, Drag::Attached { transferable: true } | Drag::Transfer(_))) = &mut self.active
                && *owner == from { *owner = to; }
        }
        fn note_release(&mut self) { self.released = self.active.is_some(); }
        fn take(&mut self, window: Option<HostWindowId>) -> Option<(HostWindowId, Drag)> {
            let drag = self.active.take_if(|(id, _)| window.is_none_or(|window| window == *id))?;
            self.released = false;
            Some(drag)
        }
    }
}

pub(super) struct Driver<A> {
    pub(super) session: HostSession,
    pub(super) app: A,
    pub(super) check_popup_lifetimes: bool,
    pub(super) gpu_recovery: GpuRecovery,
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

fn finish_presentation<H>(
    host: &mut H,
    settle: impl FnOnce(&mut H),
    take_lock: impl FnOnce(&mut H) -> Option<bool>,
    apply_lock: impl FnOnce(&mut H, InputResponse),
) {
    settle(host);
    if let Some(lock) = take_lock(host) {
        apply_lock(
            host,
            InputResponse {
                pointer_lock: Some(lock),
                ..Default::default()
            },
        );
    }
}

pub(super) fn drain_actions(
    app: &mut impl HostApp,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
) -> Vec<HostCommand> {
    let commands = app.on_actions(surface, ui, event, response);
    for action in ui.store.drain_actions(&mut ui.tree) {
        app.unhandled_action(surface, action);
    }
    let cues = ui.tree.drain_cues().collect::<Vec<_>>();
    if !cues.is_empty() {
        app.on_cues(surface, &cues);
    }
    response.pointer_lock = ui
        .tree
        .take_pointer_lock_request()
        .or(response.pointer_lock);
    commands
}

pub(super) fn suspend_surface(
    app: &mut impl HostApp,
    surfaces: &mut Surfaces,
    surface: SurfaceId,
) -> Vec<HostCommand> {
    let Some((ui, lifecycle)) = surfaces.get_mut(&surface) else {
        return Vec::new();
    };
    ui.suspend();
    let commands = drain_actions(app, surface, ui, None, &mut InputResponse::default());
    match lifecycle {
        KeepLifecycle::Release => ui.list = DrawList::new(),
        KeepLifecycle::Destroy => {
            ui.store.remove_tree(ui.tree.id());
            surfaces.remove(&surface);
        }
        KeepLifecycle::Keep => {}
    }
    commands
}

fn has_active_overlay(ui: &HostedSurface) -> bool {
    use fret_core::{behaviors::LayerKind, semantics::SemanticsFlags};

    ui.tree.surface_layers(ui.root).any(|layer| {
        matches!(
            layer.kind,
            LayerKind::Popover | LayerKind::Menu | LayerKind::Modal
        ) && !ui
            .tree
            .semantic_flags(layer.root)
            .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
    })
}

impl<A: HostApp> Driver<A> {
    fn commands(&mut self, event_loop: &ActiveEventLoop, commands: Vec<HostCommand>) {
        use HostCommand::*;
        for command in commands {
            let host = &mut self.session;
            let result = match command {
                TearOut { surface, config } => {
                    let id = HostWindowId(host.next_window);
                    host.next_window += 1;
                    self.present_at(event_loop, surface, id, Some(window_attributes(&config)))
                }
                Dock { surface, window } => self.present_at(event_loop, surface, window, None),
                OpenPopup(popup) => self.open_popup(event_loop, popup),
                ClosePopup(surface) => {
                    self.close_popup(event_loop, surface);
                    Ok(())
                }
                Show(surface) => {
                    let window = host.dock.window(surface).unwrap_or(HostWindowId::PRIMARY);
                    self.present_at(event_loop, surface, window, None)
                }
                Zoom { window, factor } => {
                    if let Some(window) = live_window(&mut host.windows, window)
                        && factor.is_finite()
                    {
                        window.coordinates.set_zoom(factor.clamp(0.25, 4.0));
                        window.extracted = None;
                        window.window.request_redraw();
                    }
                    Ok(())
                }
                Redraw(surface) => {
                    if let Some(window) = host
                        .dock
                        .window(surface)
                        .and_then(|id| live_window(&mut host.windows, id))
                    {
                        window.window.request_redraw();
                    }
                    Ok(())
                }
                #[cfg(feature = "vello")]
                RemoveVelloLayer(texture) => {
                    let _ = host.remove_vello_layer(texture);
                    Ok(())
                }
                SetPointerLock { window, owner } => live_window(&mut host.windows, window)
                    .is_some_and(|window| window.set_lock(owner))
                    .then_some(())
                    .ok_or(HostError::Dock),
                Exit => {
                    host.shutdown(event_loop);
                    Ok(())
                }
            };
            if let Err(error) = result {
                self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
            }
        }
    }

    records! {
        pub(super) fn present_at(
            &mut self, event_loop: &ActiveEventLoop, surface: SurfaceId, id: HostWindowId,
            create: Option<WindowAttributes>,
        ) -> Result<(), HostError> {
            let host = &mut self.session;
            let source = host.dock.window(surface);
            if host.exiting
                || source.and_then(|id| host.windows.get(&id)).is_some_and(|w| w.popup.is_some())
                || host.windows.get(&id).map_or(create.is_none(), |w| {
                    w.retiring || w.popup.is_some() || matches!(w.pending, Some((_, Some(_))))
                })
                || !host.surfaces.contains_key(&surface)
                    && (source.is_none()
                        || !restore_surface(&mut self.app, &mut host.surfaces, surface))
            {
                return Err(HostError::Dock);
            }
            let transfer = (source != Some(id)).then(|| {
                    host.dock
                        .begin_presentation(surface, id).ok_or(HostError::Dock)
                })
                .transpose()?;
            let creating = create.is_some();
            if let Some(attributes) = create
                && let Err(error) = host.open(event_loop, id, attributes)
            {
                if let Some(ticket) = transfer {
                    host.dock
                        .acknowledge(ticket, PresentationReceipt::Dropped(id));
                }
                if let Some(ticket) = host.dock.begin_retirement(id) {
                    let _ = host.dock.acknowledge_retirement(ticket);
                }
                return Err(error);
            }
            let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
            if creating {
                window.window.set_visible(true);
            }
            if window.active != Some(surface) {
                window.pending = Some((surface, transfer));
            }
            window.window.request_redraw();
            Ok(())
        }
        pub(super) fn close(&mut self, event_loop: &ActiveEventLoop, plan: ClosePlan, decision: CloseDecision) {
            let Some(CloseOutcome::Approved(surfaces)) = self.session.dock.resolve_close(&plan, decision)
            else { return; };
            self.session.clear_drag(event_loop, Some(plan.window()));
            for surface in surfaces {
                if let Some((_, lifecycle)) = self.session.surfaces.get_mut(&surface) {
                    *lifecycle = KeepLifecycle::Destroy;
                }
                self.suspend(event_loop, surface);
            }
            if plan.window() == HostWindowId::PRIMARY { self.session.shutdown(event_loop); }
            else { self.session.retire(event_loop, plan.window()); }
            self.sync_popups(event_loop, plan.window());
        }
        pub(super) fn suspend(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
            let commands = suspend_surface(&mut self.app, &mut self.session.surfaces, surface);
            self.commands(event_loop, commands);
        }

        fn settle_frame(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, surface: SurfaceId) {
            let pending = self.session.windows.get_mut(&id).and_then(|w| w.pending.take());
            let Some((_, ticket)) = pending else { return; };
            let moved = ticket.and_then(|ticket| {
                self.session.dock.acknowledge(ticket, PresentationReceipt::Presented(id))
            });
            if ticket.is_some() && moved.is_none() {
                return;
            }
            if self.session.windows[&id].active != Some(surface) { self.session.clear_drag(event_loop, Some(id)); }
            let now = Instant::now();
            let previous = self.session.windows.get_mut(&id).expect("presented window")
                .show(Some(surface), &mut self.session.surfaces, now);
            if let Some(previous) = previous.filter(|&old| old != surface) {
                self.suspend(event_loop, previous);
            }
            if let Some(PresentationOutcome::Presented { bindings, .. }) = moved {
                for binding in bindings {
                    let Some(source) = binding.source else { continue; };
                    let host = &mut self.session;
                    if host.windows.get(&source).is_some_and(|window| window.active == Some(binding.surface)) {
                        if binding.surface == surface { host.drag.rebind(source, id); }
                        host.clear_drag(event_loop, Some(source));
                        let window = host.windows.get_mut(&source).expect("presented source");
                        window.show(None, &mut host.surfaces, now);
                        window.extracted = None;
                        let next = host.dock.surfaces(source).find(|&next| restore_surface(&mut self.app, &mut host.surfaces, next));
                        window.pending = next.map(|next| (next, None));
                        if next.is_some() {
                            window.window.request_redraw();
                        }
                    }
                    if source != HostWindowId::PRIMARY && host.dock.surfaces(source).next().is_none() {
                        host.retire(event_loop, source);
                    }
                    self.sync_popups(event_loop, source);
                }
            }
            if let Some((window, active, ui)) = self.session.active_mut(id) && active == surface {
                if let Some(focus) = ui.focused.take() {
                    ui.tree.set_focus(Some(focus));
                }
                if ui.tree.has_dirty_visuals() {
                    window.window.request_redraw();
                }
            }
            self.sync_window_input(event_loop, id);
        }

        pub(super) fn drop_frame(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
            let host = &mut self.session;
            let Some((surface, ticket)) = host.windows.get_mut(&id).and_then(|w| w.pending.take())
            else { return; };
            if let Some(ticket) = ticket {
                host.dock.acknowledge(ticket, PresentationReceipt::Dropped(id));
            }
            for (&key, window) in &mut host.windows {
                if !window.retiring && (key == id || window.active == Some(surface)) {
                    window.extracted = None;
                    if window.active.is_some() { window.window.request_redraw(); }
                }
            }
            if !host.dock.is_admitted(id) { host.retire(event_loop, id); }
        }

        fn redraw(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) -> Result<(), HostError> {
            if self.session.gpu.as_ref().is_none_or(|gpu| gpu.errors.is_lost()) {
                return Ok(());
            }
            if self.sync_popup(id).is_none() {
                self.close_popup_at(event_loop, id);
                return Ok(());
            }
            use wgpu::CurrentSurfaceTexture as Acquire;
            let host = &mut self.session;
            let (Some(window), Some(gpu)) = (live_window(&mut host.windows, id), host.gpu.as_mut())
            else {
                return Ok(());
            };
            if window.coordinates.pixels.contains(&0) {
                return Ok(());
            }
            let Some(surface) = window.pending.map(|(id, _)| id).or(window.active) else {
                return Ok(());
            };
            let Some(graphics) = &window.gpu else {
                let instance = host.instance.as_ref().expect("active GPU instance");
                let surface = instance.create_surface(window.window.clone()).map_err(gpu_error)?;
                let size = window.window.inner_size();
                if let Some(graphics) = WindowGpu::new(surface, gpu, size)? {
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
                Acquire::Occluded => return Ok(()),
                status @ (Acquire::Outdated | Acquire::Lost) => {
                    if gpu.errors.is_lost() { return Ok(()); }
                    if matches!(status, Acquire::Lost) {
                        window.gpu = None;
                        window.window.request_redraw();
                    } else {
                        window.resize(Some(gpu), window.window.inner_size());
                    }
                    return Ok(());
                }
                Acquire::Validation if gpu.errors.is_lost() => return Ok(()),
                Acquire::Validation => return Err(gpu_error("invalid surface configuration")),
            };
            let (ui, _) = host.surfaces.get_mut(&surface).ok_or(HostError::Dock)?;
            let validation = window.pending.is_some().then(|| gpu.device.push_error_scope(wgpu::ErrorFilter::Validation));
            let now = Instant::now();
            let dt = window.frame.replace(now).map_or(0.0, |then| (now - then).as_secs_f32().min(0.1));
            // The source window owns the clock until a pending presentation is accepted.
            if window.active == Some(surface) {
                window.caret_clock.tick(ui, now);
            }
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let screen = window.coordinates.surface();
            let mut input = window.frame_input(ui, dt);
            input.force_extract = window.extracted != Some(surface);
            if input.force_extract {
                ui.layout_with_app(surface, input, &mut self.app);
            }
            let redraw = self.app.before_frame(surface, ui, gpu, &mut encoder, screen, dt);
            if gpu.errors.is_lost() { return Ok(()); }
            #[cfg(feature = "vello")]
            let mut prepass = host.vectors.get_or_insert_with(|| {
                fret_wgpu::VelloLayerRenderer::new(&gpu.device, &gpu.queue)
            }).begin_prepass();
            #[cfg(feature = "vello")]
            let validation = validation.or_else(|| Some(gpu.device.push_error_scope(wgpu::ErrorFilter::Validation)));
            #[cfg(feature = "vello")]
            self.app.vector_frame(surface, ui, VectorFrame::new(&mut prepass, &mut encoder, screen))?;
            #[cfg(feature = "vello")]
            let mut registry = gpu.renderer.texture_transaction();
            #[cfg(feature = "vello")]
            let prepass = prepass.stage_registry(|layer, desc| registry.stage(fret_render::TextureId(layer.0), desc))?;
            #[cfg(feature = "vello")]
            let renderer = &mut *registry;
            #[cfg(not(feature = "vello"))]
            let renderer = &mut gpu.renderer;
            ui.step_with_app(surface, input, &mut self.app)?;
            window.extracted = Some(surface);
            window.set_ui_cursor(ui.tree.cursor_icon(PointerId::Mouse));
            let graphics = window.gpu.as_mut().expect("acquired window surface");
            let target = PassTargetKey::new(graphics.config.format);
            ui.frame_stats = if self.app.wants_batch_trace(surface) {
                let (stats, mut trace) = renderer.prepare_with_trace(
                    &mut graphics.pass, &gpu.queue, &ui.list, target, screen, &ui.text,
                )?;
                self.app.batch_trace(surface, &mut trace);
                stats
            } else {
                renderer.prepare_with_resolver(&mut graphics.pass, &gpu.queue, &ui.list, target, screen, &ui.text)?
            };
            let extent = [frame.texture.width(), frame.texture.height()];
            renderer.prepare_layers(&mut graphics.pass, &mut encoder, extent, fret_wgpu::BackdropSource::Clear(wgpu::Color::BLACK))?;
            let view = frame.texture.create_view(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, resolve_target: None, depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                renderer.render_screen(&graphics.pass, &mut fret_wgpu::UiRenderPass::new(&mut pass, extent))?;
            }
            let _submission = gpu.queue.submit([encoder.finish()]);
            // A rejected command buffer can still return a submission index.
            if !validate_submission(&gpu.errors, || {
                validation.and_then(|scope| pollster::block_on(scope.pop())).map(gpu_error)
            })? {
                return Ok(());
            }
            #[cfg(feature = "vello")]
            {
                prepass.submitted(&_submission);
                registry.submitted(&_submission);
            }
            window.window.pre_present_notify();
            gpu.queue.present(frame);
            if gpu.errors.is_lost() { return Ok(()); }
            let stats = ui.frame_stats;
            if suboptimal {
                window.resize(Some(gpu), window.window.inner_size());
            }
            if redraw == RedrawPolicy::Continuous || ui.tree.has_active_animations() {
                window.window.request_redraw();
            }
            finish_presentation(
                self,
                |driver| driver.settle_frame(event_loop, id, surface),
                |driver| {
                    let (_, active, ui) = driver.session.active_mut(id)?;
                    (active == surface).then(|| ui.tree.take_pointer_lock_request()).flatten()
                },
                |driver, response| { driver.actions(event_loop, id, None, response); },
            );
            if self.session.active_mut(id).is_some_and(|(_, _, ui)| ui.tree.has_input_output()) {
                self.actions(event_loop, id, None, InputResponse::default());
            }
            self.sync_popups(event_loop, id);
            self.refresh_native(id);
            let commands = self.app.presented(surface, id, stats);
            self.commands(event_loop, commands);
            Ok(())
        }

        fn refresh_native(&mut self, id: HostWindowId) {
            if let Some((window, _, ui)) = self.session.active_mut(id) {
                window.update_ime(ui);
                let target = GraftTarget { tree_id: ui.tree_id, scale: window.coordinates.scale() };
                window.a11y.update_if_active(&ui.tree, ui.root, &mut ui.text, target,
                    |update| window.accesskit.update_if_active(update));
            }
        }

        fn actions(
            &mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Option<&InputEvent>,
            mut response: InputResponse,
        ) -> InputResponse {
            let Some((window, surface, ui)) = self.session.active_mut(id)
            else { return InputResponse::default(); };
            let mut commands = drain_actions(&mut self.app, surface, ui, event, &mut response);
            if response
                .pointer_lock.is_some_and(|lock| !window.pointer_lock(lock))
            {
                response = ui.widgets.dispatch(&mut ui.tree, ui.root, MOUSE_CANCEL, Default::default());
                commands.extend(drain_actions(
                    &mut self.app, surface, ui, Some(&MOUSE_CANCEL), &mut response,
                ));
                if response.pointer_lock == Some(false) { window.pointer_lock(false); }
            }
            if matches!(event, Some(InputEvent::PointerMove { .. } | InputEvent::PointerDown { .. }
                | InputEvent::PointerUp { .. } | InputEvent::PointerLeave { .. } | InputEvent::Wheel { .. })) {
                window.set_ui_cursor(ui.tree.cursor_icon(PointerId::Mouse));
            }
            window.window.request_redraw();
            response.accepts_text &= response.target == ui.tree.focused();
            self.commands(event_loop, commands);
            response
        }

        fn dispatch(
            &mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: InputEvent,
        ) -> InputResponse {
            let Some((window, surface, ui)) = self.session.active_mut(id)
            else { return InputResponse::default(); };
            let caret_changed = window.caret_clock.tick(ui, Instant::now());
            let input = window.frame_input(ui, 0.0);
            if let Err(error) = refresh_input_layout(ui, &event, surface, input, &mut self.app) {
                if caret_changed { window.window.request_redraw(); }
                self.app.on_error(id, &error.to_string());
                return InputResponse::default();
            }
            if self.app.intercept_input(surface, ui, &event) {
                window.window.request_redraw();
                return InputResponse { consumed: true, ..Default::default() };
            }
            let response = surface_input(ui, &event, |write| {
                if window.clipboard.is_none() { window.clipboard = arboard::Clipboard::new().ok(); }
                let clipboard = window.clipboard.as_mut()?;
                match write {
                    Some(text) => clipboard.set_text(text).ok().map(|()| String::new()),
                    None => clipboard.get_text().ok(),
                }
            });
            if let Some(drag) = ui
                .tree.drag_session().filter(|drag| drag.pointer() == PointerId::Mouse)
            {
                let transferable = drag.payload().kind != DragKindId::DOCK;
                let floating = !transferable && id != HostWindowId::PRIMARY && drag.payload().handle == surface.0;
                if self.session.drag.active.replace((id, Drag::Attached { transferable })).is_none() {
                    event_loop.listen_device_events(DeviceEvents::Always);
                }
                if floating {
                    self.detach_drag(event_loop, id);
                }
            } else if matches!(self.session.drag.active, Some((owner, Drag::Attached { .. })) if owner == id) {
                self.session.clear_drag(event_loop, Some(id));
            }
            self.actions(event_loop, id, Some(&event), response)
        }

        fn leave_drag_window(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
            if matches!(self.session.drag.active, Some((owner, Drag::Attached { .. })) if owner == id) {
                self.detach_drag(event_loop, id);
            }
        }
        fn detach_drag(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
            let host = &mut self.session;
            let Some((window, surface, ui)) = host.active_mut(id) else { return; };
            let Some(drag) = ui.tree.take_drag_session() else { host.clear_drag(event_loop, Some(id)); return; };
            window.extracted = None;
            window.window.request_redraw();
            if drag.payload().kind != DragKindId::DOCK {
                host.drag.active = Some((id, Drag::Transfer(drag)));
            } else if id != HostWindowId::PRIMARY && drag.payload().handle == surface.0 {
                host.drag.active = Some((id, Drag::Floating(surface)));
                if !host.passthrough(id, true) {
                    host.clear_drag(event_loop, Some(id));
                }
            } else {
                host.clear_drag(event_loop, Some(id));
            }
        }
        // Check the candidate against the client bounds and UI drop policy.
        fn drag_destination(&mut self, id: HostWindowId, cursor: PhysicalPosition<f64>) -> Option<[f32; 2]> {
            let host = &self.session;
            let window = host.windows.get(&id)?;
            let point = window.point(cursor)?;
            let surface = window.active?;
            let (ui, _) = host.surfaces.get(&surface)?;
            if window.lock != LockOwner::None || has_active_overlay(ui) { return None; }
            let clearance = self.app.pointer_clearance(surface, ui, point);
            let destination = match host.drag.active {
                Some((source, Drag::Floating(_))) => host.dock.destination_through(source, surface, clearance),
                _ => host.dock.destination(surface, clearance),
            };
            (destination == Some(id)).then_some(point)
        }

        fn mouse(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Mouse) {
            if matches!(event, Mouse::Down(PointerButton::Primary)) {
                self.cancel_drag(event_loop);
            }
            let released = matches!(event, Mouse::Up(PointerButton::Primary));
            let moving = released || matches!(event, Mouse::Move(_));
            if moving && let Some((owner, Drag::Attached { .. })) = self.session.drag.active && owner != id {
                self.detach_drag(event_loop, owner);
            }
            let Some(window) = self.session.windows.get(&id) else { return; };
            if let Some((source, Drag::Floating(surface))) = self.session.drag.active {
                if released {
                    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                    if source == id {
                        self.session.drag.note_release();
                        return;
                    }
                    let hit = if source == id { native_drop_target(&self.session, source) }
                        else { window.cursor.map(|cursor| (id, cursor)) };
                    self.drop_floating(event_loop, source, surface, hit);
                }
                return;
            }
            if let Some(cursor) = window.cursor {
                let point = window.coordinates.logical([cursor.x, cursor.y]);
                if moving && matches!(self.session.drag.active, Some((_, Drag::Transfer(_)))) {
                    if let Some(hit) = self.drag_destination(id, cursor) {
                        let Some((source, Drag::Transfer(drag))) = self.session.drag.active.take() else { unreachable!() };
                        let (_, _, ui) = self.session.active_mut(id).expect("admitted drag destination");
                        match ui.tree.resume_drag_session(ui.root, drag, hit) {
                            Ok(()) => {
                                self.session.drag.active = Some((id, Drag::Attached { transferable: true }));
                                self.dispatch(event_loop, id, event.at(PointerId::Mouse, hit));
                            }
                            Err(drag) => self.session.drag.active = Some((source, Drag::Transfer(drag))),
                        }
                    }
                } else {
                    self.dispatch(event_loop, id, event.at(PointerId::Mouse, point));
                }
            }
            if released { self.cancel_drag(event_loop); }
        }

        fn drop_floating(&mut self, event_loop: &ActiveEventLoop, source: HostWindowId, surface: SurfaceId,
            hit: Option<(HostWindowId, PhysicalPosition<f64>)>) {
            let hit = hit.filter(|&(id, cursor)| source != id && self.drag_destination(id, cursor).is_some());
            self.cancel_drag(event_loop);
            if let Some((id, _)) = hit && let Err(error) = self.present_at(event_loop, surface, id, None) {
                self.app.on_error(id, &error.to_string());
            }
        }
    }

    fn sync_window_input(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        let Some((window, _, ui)) = self.session.active_mut(id) else {
            return;
        };
        let focused = window.window.has_focus();
        let modifiers = if focused {
            input_modifiers(window.modifiers)
        } else {
            Default::default()
        };
        ui.tree.set_input_modifiers(modifiers);
        if focused != ui.tree.window_has_focus(ui.root) {
            self.focus_changed(event_loop, id, focused);
        }
    }

    fn focus_changed(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, focused: bool) {
        self.check_popup_lifetimes = true;
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        if focused {
            window.focused_at = Some(Instant::now());
        }
        if !focused {
            window.set_modifiers(NativeModifiers::default(), &mut self.session.surfaces);
            window.touches.clear();
            window.files.leave();
            window.set_lock(LockOwner::None);
            self.leave_drag_window(event_loop, id);
        }
        self.dispatch(event_loop, id, InputEvent::WindowFocus(focused));
        if !focused && let Some(window) = live_window(&mut self.session.windows, id) {
            window.disable_ime();
        }
    }

    fn cancel_drag(&mut self, event_loop: &ActiveEventLoop) {
        if let Some((id, response)) = self.session.clear_drag(event_loop, None) {
            self.actions(event_loop, id, Some(&MOUSE_CANCEL), response);
        }
    }

    fn dispatch_file_batch(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let windows: Vec<_> = self
            .session
            .windows
            .iter()
            .filter(|(_, window)| {
                !window.retiring && window.active.is_some() && window.files.pending()
            })
            .map(|(&id, _)| id)
            .collect();
        for id in windows {
            let Some(window) = live_window(&mut self.session.windows, id) else {
                continue;
            };
            let point = window
                .files
                .is_hovering()
                .then(|| self.session.file_pointer(id))
                .flatten();
            if let Some(window) = live_window(&mut self.session.windows, id)
                && let Some(event) = window.files.drain(point)
            {
                self.dispatch(event_loop, id, event);
            }
        }
        self.session
            .windows
            .values()
            .any(|window| !window.retiring && window.active.is_some() && window.files.is_hovering())
    }
}

const MOUSE_CANCEL: InputEvent = InputEvent::PointerCancel {
    id: PointerId::Mouse,
};

impl HostSession {
    records! {
        fn drag_has_window(&self) -> bool {
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            if let Some((id, Drag::Floating(_))) = self.drag.active
                && let Some(window) = self.windows.get(&id)
                && matches!(window.window.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Wayland(_)))
            {
                // A peer window can receive CursorEntered later in the current event batch.
                return self.windows.values().any(|w| !w.retiring && w.cursor_entered);
            }
            self.windows.values().any(|w| !w.retiring && w.window.has_focus())
        }

        pub(super) fn clear_drag(&mut self, event_loop: &ActiveEventLoop, window: Option<HostWindowId>) -> Option<(HostWindowId, InputResponse)> {
            let (id, drag) = self.drag.take(window)?;
            event_loop.listen_device_events(DeviceEvents::WhenFocused);
            if matches!(drag, Drag::Floating(_)) {
                self.passthrough(id, false);
            }
            let (window, _, ui) = self.active_mut(id)?;
            let response = ui.widgets.dispatch(&mut ui.tree, ui.root, MOUSE_CANCEL, Default::default());
            if response.pointer_lock == Some(false) { window.pointer_lock(false); }
            window.extracted = None;
            window.window.request_redraw();
            Some((id, response))
        }

        fn passthrough(&mut self, id: HostWindowId, enabled: bool) -> bool {
            let Some(window) = self.windows.get(&id) else { return false; };
            let Some(effect) = self.dock.set_pointer_passthrough(id, enabled) else { return false; };
            let applied = window.window.set_cursor_hittest(!effect.enabled()).is_ok();
            let ack = if applied { PointerPassthroughAck::Applied } else { PointerPassthroughAck::Failed };
            self.dock.acknowledge_pointer_passthrough(effect, ack);
            applied
        }
    }
}

impl<A: HostApp> Driver<A> {
    fn finish_retirement(&mut self, ticket: RetirementTicket) {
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

    fn gpu_error(&mut self, error: &str) {
        for (&id, window) in &self.session.windows {
            if !window.retiring {
                self.app.on_error(id, error);
            }
        }
    }

    pub(super) fn recover_gpu(&mut self, now: Instant) -> Result<(), HostError> {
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
                self.gpu_recovery
                    .schedule(device, Instant::now(), &reason)?;
                self.gpu_error(&reason);
            }
        }
        Ok(())
    }
}

impl<A: HostApp> ApplicationHandler<HostEvent> for Driver<A> {
    records! {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.session.windows.contains_key(&HostWindowId::PRIMARY) {
                return;
            }
            let config = self.session.config.clone();
            let result = self.session.open(event_loop, HostWindowId::PRIMARY, window_attributes(&config));
            if let Err(error) = result {
                self.session.fatal = Some(error);
                event_loop.exit();
                return;
            }
            let _ = self.session.dock.register(SurfaceId::ROOT, HostWindowId::PRIMARY);
            let window = self.session.windows.get_mut(&HostWindowId::PRIMARY).expect("primary window");
            window.show(Some(SurfaceId::ROOT), &mut self.session.surfaces, Instant::now());
            window.window.set_visible(true);
            window.window.request_redraw();
            self.sync_window_input(event_loop, HostWindowId::PRIMARY);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HostEvent) {
        match event {
            HostEvent::Accessibility(event) => {
                let Some(&id) = self.session.native.get(&event.window_id) else {
                    return;
                };
                let Some(window) = live_window(&mut self.session.windows, id) else {
                    return;
                };
                match event.window_event {
                    AccessEventKind::InitialTreeRequested => {
                        window.a11y.set_active(true);
                        window.window.request_redraw();
                    }
                    AccessEventKind::AccessibilityDeactivated => window.a11y.set_active(false),
                    AccessEventKind::ActionRequested(request) => {
                        let Some((surface, ui)) = window.active_surface(&mut self.session.surfaces)
                        else {
                            return;
                        };
                        let caret_changed = window.caret_clock.tick(ui, Instant::now());
                        let handled =
                            ui.accessibility_action(surface, &mut self.app, &window.a11y, request);
                        if handled {
                            self.actions(event_loop, id, None, InputResponse::default());
                        } else if caret_changed {
                            window.window.request_redraw();
                        }
                    }
                }
            }
            HostEvent::Commands(commands) => self.commands(event_loop, commands),
            HostEvent::ResolveClose { plan, decision } => self.close(event_loop, plan, decision),
            HostEvent::GpuDrained(ticket) => self.finish_retirement(ticket),
            HostEvent::GpuError {
                device,
                error,
                lost,
            } => {
                // Terminal callbacks wake the loop. The recovery path also sees losses reported
                // before an event-loop proxy was attached, and handles each device once.
                if !lost
                    && self.session.gpu.as_ref().is_some_and(|gpu| {
                        !gpu.errors.is_lost() && std::sync::Arc::ptr_eq(&gpu.errors, &device)
                    })
                {
                    self.gpu_error(&error);
                }
            }
        }
    }

    records! {
        fn window_event(&mut self, event_loop: &ActiveEventLoop, native: WindowId, event: WindowEvent) {
            let Some(&id) = self.session.native.get(&native) else {
                return;
            };
            let Some(window) = live_window(&mut self.session.windows, id) else {
                return;
            };
            window.accesskit.process_event(&window.window, &event);
            if matches!(&event, WindowEvent::Resized(_) | WindowEvent::Occluded(_)) {
                self.check_popup_lifetimes = true;
            }
            match event {
                WindowEvent::RedrawRequested => {
                    if let Err(error) = self.redraw(event_loop, id) && self.session.lost_gpu().is_none() {
                        if !self.close_popup_at(event_loop, id) {
                            self.drop_frame(event_loop, id);
                        }
                        self.app.on_error(id, &error.to_string());
                    }
                }
                WindowEvent::Moved(_) => self.sync_popups(event_loop, id),
                WindowEvent::Resized(size) => {
                    window.resize(self.session.gpu.as_ref(), size);
                }
                WindowEvent::ScaleFactorChanged { scale_factor, inner_size_writer } => {
                    let limit = self.session.gpu.as_ref().filter(|gpu| !gpu.errors.is_lost())
                        .map(|gpu| gpu.device.limits().max_texture_dimension_2d);
                    window.scale_factor_changed(scale_factor, inner_size_writer, limit);
                    self.sync_popups(event_loop, id);
                }
                WindowEvent::Occluded(false) => window.window.request_redraw(),
                WindowEvent::CloseRequested if window.popup.is_some() => {
                    self.close_popup_at(event_loop, id);
                }
                WindowEvent::CloseRequested => match self.session.dock.request_close(id) {
                    Some(plan) => {
                        let decision = self.app.on_close(&plan);
                        self.close(event_loop, plan, decision);
                    }
                    None if !self.session.dock.is_admitted(id) => self.drop_frame(event_loop, id),
                    None => {}
                },
                WindowEvent::Focused(focused) => {
                    self.focus_changed(event_loop, id, focused);
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                WindowEvent::CursorEntered { .. } => {
                    window.cursor_entered = true;
                    #[cfg(target_os = "linux")]
                    window.files.cursor_entered();
                    self.session.cursor_window = Some(id);
                }
                WindowEvent::CursorMoved { position, .. } => {
                    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                    { self.session.cursor_window = Some(id); }
                    let prior = window.cursor.replace(position).unwrap_or(position);
                    let delta = window
                        .coordinates
                        .logical([position.x - prior.x, position.y - prior.y]);
                    if window.lock == LockOwner::None {
                        self.mouse(event_loop, id, Mouse::Move(delta));
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    if window.lock != LockOwner::None {
                        return;
                    }
                    let dragging = matches!(self.session.drag.active, Some((owner, Drag::Attached { .. })) if owner == id);
                    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                    let preserve_cursor = matches!(self.session.drag.active, Some((owner, Drag::Floating(_))) if owner == id);
                    #[cfg(any(target_os = "macos", target_os = "windows"))]
                    let preserve_cursor = false;
                    #[cfg(target_os = "linux")]
                    if matches!(window.window.window_handle().map(|handle| handle.as_raw()), Ok(RawWindowHandle::Wayland(_))) {
                        let point = window.cursor.and_then(|cursor| window.point(cursor));
                        window.files.cursor_left(point);
                    }
                    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                    {
                        window.cursor_entered = false;
                        if !preserve_cursor && self.session.cursor_window == Some(id) { self.session.cursor_window = None; }
                    }
                    if !preserve_cursor && (dragging || window
                        .active
                        .and_then(|surface| self.session.surfaces.get(&surface))
                        .is_none_or(|(ui, _)| ui.tree.pointer_capture(PointerId::Mouse).is_none()))
                    {
                        window.cursor = None;
                    }
                    self.dispatch(event_loop, id, InputEvent::PointerLeave { id: PointerId::Mouse });
                    self.leave_drag_window(event_loop, id);
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    self.mouse(event_loop, id, mouse_button(button, state))
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let delta = match delta {
                        MouseScrollDelta::LineDelta(x, y) => [-x * 24.0, -y * 24.0],
                        MouseScrollDelta::PixelDelta(pos) => {
                            window.coordinates.logical([-pos.x, -pos.y])
                        }
                    };
                    if window.cursor.and_then(|cursor| window.point(cursor)).is_some() {
                        let modifiers = input_modifiers(window.modifiers);
                        self.mouse(event_loop, id, Mouse::Wheel(delta, modifiers));
                    }
                }
                WindowEvent::HoveredFile(path) => window.files.hover(path),
                WindowEvent::HoveredFileCancelled => window.files.leave(),
                WindowEvent::DroppedFile(path) => {
                    let point = window.files.needs_drop_point().then(|| self.session.file_pointer(id)).flatten();
                    if let Some(window) = live_window(&mut self.session.windows, id) {
                        window.files.drop_file(path, point);
                    }
                }
                WindowEvent::Touch(touch) => {
                    if let Some(event) = window.touches.route(window.coordinates, touch) {
                        self.dispatch(event_loop, id, event);
                    }
                }
                WindowEvent::ModifiersChanged(modifiers) => {
                    window.set_modifiers(modifiers, &mut self.session.surfaces);
                }
                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic,
                    ..
                } => {
                    let key = NativeKey::from_winit(&event, window.modifiers, is_synthetic);
                    if key.cancels_drag() {
                        self.cancel_drag(event_loop);
                    }
                    key.dispatch(|event| self.dispatch(event_loop, id, event));
                }
                WindowEvent::Ime(ime) => {
                    if let Some(event) = ime_input(ime) {
                        self.dispatch(event_loop, id, event);
                    } else if window.invalidate_ime_area() {
                        // Wayland can activate text input after the first cursor area was sent.
                        window.window.request_redraw();
                    }
                }
                _ => {}
            }
        }
    }

    records! {
        fn device_event(&mut self, event_loop: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
            if let DeviceEvent::Button { button: PRIMARY_DEVICE_BUTTON, state: ElementState::Released } = event {
                // A native window can receive the same release later in this event batch.
                self.session.drag.note_release();
            }
            let DeviceEvent::MouseMotion { delta: (x, y) } = event else { return; };
            let Some((&id, window)) = self.session.windows.iter().find(|(_, w)| w.lock != LockOwner::None)
            else { return; };
            let Some(cursor) = window.cursor else { return; };
            let point = window.coordinates.logical([cursor.x, cursor.y]);
            let movement =
                Mouse::Move(window.coordinates.logical([x, y])).at(PointerId::Mouse, point);
            if window.lock == LockOwner::FretWidget {
                self.dispatch(event_loop, id, movement);
            } else {
                self.actions(event_loop, id, Some(&movement), InputResponse::default());
            }
        }
        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            // A popup can gain focus in the same event batch that its owner loses it.
            if std::mem::take(&mut self.check_popup_lifetimes) {
                self.dismiss_inactive_popups(event_loop);
            }
            let hovering_files = self.dispatch_file_batch(event_loop);
            let host = &self.session;
            if host.drag.released && let Some((source, Drag::Floating(surface))) = host.drag.active {
                self.drop_floating(event_loop, source, surface, native_drop_target(host, source));
            } else if host.drag.active.is_some() && (host.drag.released || !host.drag_has_window()
                || matches!(host.drag.active, Some((id, Drag::Attached { .. })) if host.windows.get(&id).and_then(|w| w.active)
                    .and_then(|surface| host.surfaces.get(&surface)).is_none_or(|(ui, _)| ui.tree.drag_session().is_none()))) {
                self.cancel_drag(event_loop);
            }
            if let Some(gpu) = self.session.gpu.as_ref().filter(|gpu| !gpu.errors.is_lost()) {
                let _ = gpu.device.poll(wgpu::PollType::Poll);
            }
            if let Err(error) = self.recover_gpu(Instant::now()) {
                self.gpu_error(&error.to_string());
                self.session.fatal = Some(error);
                self.session.shutdown(event_loop);
            }
            if self.session.exiting && self.session.windows.is_empty() {
                event_loop.exit();
                return;
            }
            let draining = self.session.windows.values().any(|window| window.retiring);
            let interval = if draining { Some(4) } else if hovering_files { Some(16) } else { None };
            let now = Instant::now();
            let gpu_retry = self.gpu_recovery.deadline().filter(|_| !self.session.exiting);
            let mut deadline = interval.map(|ms| now + Duration::from_millis(ms))
                .into_iter().chain(gpu_retry).min();
            let host = &mut self.session;
            for window in host.windows.values_mut().filter(|w| !w.retiring && !w.coordinates.pixels.contains(&0)) {
                let Some((_, ui)) = window.active_surface(&mut host.surfaces) else { continue; };
                let (changed, caret_deadline) = window.caret_clock.tick_for_wait(ui, now);
                if changed { window.window.request_redraw(); }
                deadline = deadline.into_iter().chain(caret_deadline).min();
            }
            event_loop.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        }
    }
}

#[cfg(test)]
#[path = "../../tests/support/native_drag.rs"]
mod native_drag;

#[cfg(test)]
#[path = "../../tests/support/native_gpu_submission.rs"]
mod native_gpu_submission;
