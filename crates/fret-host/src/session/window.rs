use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit_winit::Adapter;
use fret_core::{
    CursorIcon, ImePurpose, ImeQuery, InputEvent, KeyCode, LockOwner, NodeId, OccupantId, SeatId,
    SurfaceMapping, TreeId, UiScalePolicy, UiScaleSnap, behaviors::Interaction, layout::Edges,
    semantics::SemanticsFlags, text::DocRevision,
};
use fret_data::frame::SurfaceFrameInput;
use fret_render::{Color, ColorTransfer, UiSurface};
use fret_wgpu::{UiPassState, WgpuUiRenderer};
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{Ime, InnerSizeWriter, Modifiers as NativeModifiers};
use winit::event_loop::ActiveEventLoop;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorGrabMode, ImePurpose as WinitIme, Theme, Window, WindowAttributes};

#[cfg(feature = "backend-cpu")]
use super::cpu::WindowCpu;
use super::files::FileDrag;
use super::gpu::gpu_error;
use super::input::{
    TouchPositions, TrackpadHandoff, cursor_icon, ime_input, native_ime_consumes_terminating_key,
};
use super::key::input_modifiers;
use super::popup::{InTreePopups, PopupWindow};
#[cfg(feature = "backend-cpu")]
use super::{HostBackend, SharedCpuContext};
use super::{
    HostConfig, HostEnvironment, HostError, HostEvent, HostSession, HostedSurface,
    SharedGpuContext, SurfacePaintIdentity, Surfaces, frame_input,
};
use crate::a11y::{Accessibility, GraftTarget};
use crate::{HostWindowId, SurfaceId, accessors, records};

records! {
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct SurfaceCoordinates {
        pub pixels: [u32; 2], dpi: f64, zoom: f64, policy: UiScalePolicy, snap: UiScaleSnap,
    }
    impl SurfaceCoordinates {
        /// Normalizes unusable scale components to 1.0.
        pub fn new(pixels: [u32; 2], dpi: f64, zoom: f64) -> Self {
            let fallback = |value| if valid_scale(value) { value } else { 1.0 };
            let (dpi, zoom) = (fallback(dpi), fallback(zoom));
            let (dpi, zoom) = if valid_scale(dpi * zoom) { (dpi, zoom) } else { (1.0, 1.0) };
            Self { pixels, dpi, zoom, policy: UiScalePolicy::NativeDpi, snap: UiScaleSnap::Continuous }
        }
        pub fn scale(self) -> f64 { f64::from(self.mapping().scale()) }
        pub fn dpi(self) -> f64 { self.dpi }
        pub fn zoom(self) -> f64 { self.zoom }
        pub(super) fn set_zoom(&mut self, zoom: f64) { *self = Self::new(self.pixels, self.dpi, zoom).with_policy(self.policy, self.snap); }
        #[must_use]
        pub fn with_policy(mut self, policy: UiScalePolicy, snap: UiScaleSnap) -> Self { self.policy = policy; self.snap = snap; self }
        pub fn logical(self, xy: [f64; 2]) -> [f32; 2] { self.mapping().logical_point(xy.map(|p| p as f32)) }
        pub fn logical_delta(self, xy: [f64; 2]) -> [f32; 2] { xy.map(|p| (p / self.scale()) as f32) }
        pub fn surface(self) -> UiSurface { self.mapping().render_surface() }
        pub fn mapping(self) -> SurfaceMapping { self.mapping_with_safe_area(Edges::default()) }
        pub(super) fn mapping_with_safe_area(self, safe_area: Edges<f32>) -> SurfaceMapping {
            self.policy.resolve(self.pixels.map(|px| px as f32), self.dpi as f32, self.zoom as f32, self.snap,
                safe_area.map(|edge| edge * self.dpi as f32))
        }
    }
}

impl SurfaceCoordinates {
    /// Updates the DPI while retaining the last physical extent until a resize event.
    /// Returns a clamped physical size when the estimated platform proposal exceeds `limit`.
    pub fn change_dpi(
        &mut self,
        dpi: f64,
        size: PhysicalSize<u32>,
        limit: Option<u32>,
    ) -> Option<PhysicalSize<u32>> {
        let previous_dpi = self.dpi;
        *self = Self::new(self.pixels, dpi, self.zoom).with_policy(self.policy, self.snap);
        let limit = limit?;
        if self.dpi == previous_dpi || size.width == 0 || size.height == 0 {
            return None;
        }
        // Winit's writer exposes only a setter. Estimate its proposal from the last client size.
        let proposed = size.to_logical::<f64>(previous_dpi).to_physical(self.dpi);
        let [width, height] = clamped_pixels(proposed, limit);
        (width != proposed.width || height != proposed.height)
            .then_some(PhysicalSize::new(width.max(1), height.max(1)))
    }
}

fn valid_scale(value: f64) -> bool {
    let scale = value as f32;
    scale > 0.0 && scale.is_finite() && (f64::from(u32::MAX) / value) < f64::from(f32::MAX)
}

fn clamped_pixels(size: PhysicalSize<u32>, limit: u32) -> [u32; 2] {
    [size.width.min(limit), size.height.min(limit)]
}

#[derive(Clone, Copy)]
pub(super) struct WindowOptions {
    pub(super) clear_color: Color,
    present_mode: wgpu::PresentMode,
    transparent: bool,
    pub(super) theme: Option<Theme>,
    #[cfg(feature = "devtools")]
    pub(super) visual_inspector: bool,
    pub(super) scale_policy: UiScalePolicy,
    pub(super) scale_snap: UiScaleSnap,
}

impl From<&HostConfig> for WindowOptions {
    fn from(config: &HostConfig) -> Self {
        Self {
            clear_color: config.clear_color,
            present_mode: config.present_mode,
            transparent: config.transparent,
            theme: config.theme,
            #[cfg(feature = "devtools")]
            visual_inspector: config.visual_inspector,
            scale_policy: config.ui_scale_policy,
            scale_snap: config.ui_scale_snap,
        }
    }
}

fn surface_config(
    surface: &wgpu::Surface<'_>,
    gpu: &SharedGpuContext,
    size: PhysicalSize<u32>,
    options: WindowOptions,
) -> Result<wgpu::SurfaceConfiguration, HostError> {
    let caps = surface.get_capabilities(&gpu.adapter);
    config_from_capabilities(
        &caps,
        size,
        gpu.device.limits().max_texture_dimension_2d,
        options,
    )
    .ok_or_else(|| gpu_error("window surface unsupported by shared adapter"))
}

fn config_from_capabilities(
    caps: &wgpu::SurfaceCapabilities,
    size: PhysicalSize<u32>,
    limit: u32,
    options: WindowOptions,
) -> Option<wgpu::SurfaceConfiguration> {
    use wgpu::{CompositeAlphaMode as Alpha, PresentMode};

    let [width, height] = clamped_pixels(size, limit);
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|format| format.is_srgb())
        .or_else(|| caps.formats.first().copied())?;
    if caps.present_modes.is_empty() {
        return None;
    }
    let present_mode = match options.present_mode {
        mode @ (PresentMode::AutoVsync | PresentMode::AutoNoVsync) => mode,
        mode if caps.present_modes.contains(&mode) => mode,
        _ => PresentMode::AutoVsync,
    };
    let alpha_mode = if options.transparent {
        [Alpha::PreMultiplied, Alpha::Inherit, Alpha::PostMultiplied]
            .into_iter()
            .find(|mode| caps.alpha_modes.contains(mode))
            .unwrap_or(Alpha::Auto)
    } else {
        Alpha::Auto
    };
    Some(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: width.max(1),
        height: height.max(1),
        present_mode,
        desired_maximum_frame_latency: 2,
        alpha_mode,
        view_formats: Vec::new(),
    })
}

fn window_clear(color: Color, format: wgpu::TextureFormat) -> wgpu::Color {
    let encode = |channel: f32| {
        let channel = f64::from(channel);
        let encoded = if format.is_srgb() {
            channel
        } else {
            let channel = channel.clamp(0.0, 1.0);
            if channel <= 0.0031308 {
                12.92 * channel
            } else {
                1.055 * channel.powf(1.0 / 2.4) - 0.055
            }
        };
        encoded * f64::from(color.a)
    };
    wgpu::Color {
        r: encode(color.r),
        g: encode(color.g),
        b: encode(color.b),
        a: f64::from(color.a),
    }
}

fn native_pass(renderer: &WgpuUiRenderer, format: wgpu::TextureFormat) -> UiPassState {
    let mut pass = renderer.create_pass_state();
    pass.set_glyph_display_transfer(ColorTransfer::Srgb);
    if !format.is_srgb() {
        pass.set_target_encoding(ColorTransfer::Srgb);
    }
    pass
}

fn configured_pixels(size: PhysicalSize<u32>, config: &wgpu::SurfaceConfiguration) -> [u32; 2] {
    [size.width.min(config.width), size.height.min(config.height)]
}

pub(super) struct WindowGpu {
    pub(super) pass: UiPassState,
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) config: wgpu::SurfaceConfiguration,
    pub(super) clear_color: wgpu::Color,
}

impl WindowGpu {
    pub(super) fn new(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: PhysicalSize<u32>,
        options: WindowOptions,
    ) -> Result<Option<Self>, HostError> {
        if gpu.errors.is_lost() {
            return Ok(None);
        }
        let config = surface_config(&surface, gpu, size, options)?;
        Ok(gpu.errors.if_live(|| {
            surface.configure(&gpu.device, &config);
            let pass = native_pass(&gpu.renderer, config.format);
            let clear_color = window_clear(options.clear_color, config.format);
            Self {
                pass,
                surface,
                config,
                clear_color,
            }
        }))
    }
}

pub(super) struct CaretClock(Instant);

impl CaretClock {
    fn new(now: Instant) -> Self {
        Self(now)
    }

    pub(super) fn tick(&mut self, ui: &mut HostedSurface, now: Instant) -> bool {
        let previous = std::mem::replace(&mut self.0, now);
        ui.tree
            .tick_caret(now.duration_since(previous).as_secs_f32())
    }

    pub(super) fn tick_for_wait(
        &mut self,
        ui: &mut HostedSurface,
        now: Instant,
    ) -> (bool, Option<Instant>) {
        let changed = self.tick(ui, now);
        let deadline = ui
            .tree
            .caret_redraw_after(ui.root)
            .map(|seconds| now + Duration::from_secs_f32(seconds));
        (changed, deadline)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ImeUpdate {
    Allowed(bool),
    Purpose(WinitIme),
    CursorArea([f64; 4]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImeTarget {
    surface: SurfaceId,
    tree: TreeId,
    node: NodeId,
    identity: u64,
    focus_revision: u64,
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ImeSessionStamp {
    surface: SurfaceId,
    occupant: OccupantId,
    ime_session_epoch: u64,
    doc_revision: DocRevision,
}

impl ImeTarget {
    fn current(surface: SurfaceId, ui: &HostedSurface) -> Option<Self> {
        let tree = &ui.tree;
        let node = tree.focused()?;
        if !tree.window_has_focus(ui.root)
            || !tree.is_text_editing(node)
            || !tree.can_interact_in(ui.root, node, Interaction::Edit)
            || tree
                .text_edit(node)?
                .config()
                .is_some_and(|config| config.ime_purpose == ImePurpose::Password)
            || tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
        {
            return None;
        }
        Some(Self {
            surface,
            tree: tree.id(),
            node,
            identity: tree.semantics_id(node),
            focus_revision: tree.focus_revision_for_seat(SeatId::PRIMARY),
            epoch: tree.text_ime_epoch(node)?,
        })
    }
}

#[derive(Default, Clone, Copy)]
enum ImeEventState {
    #[default]
    AwaitingEnable,
    Active,
    Disabled {
        allow_commit: bool,
        needs_reenable: bool,
    },
}

#[derive(Default)]
struct ImeEscape {
    ending: Option<(ImeTarget, Instant)>,
    held: bool,
}

impl ImeEscape {
    const HANDOFF: Duration = Duration::from_millis(120);

    fn observe(&mut self, target: ImeTarget, ime: &Ime, marked: bool, now: Instant, os: &str) {
        if native_ime_consumes_terminating_key(os, ime)
            || matches!(ime, Ime::Disabled)
            || matches!(ime, Ime::Preedit(text, _) if !text.is_empty())
        {
            self.ending = None;
        } else if marked && matches!(ime, Ime::Preedit(..) | Ime::Commit(_)) {
            self.ending = Some((target, now + Self::HANDOFF));
        }
    }

    fn consume(
        &mut self,
        target: Option<ImeTarget>,
        event: &InputEvent,
        pending_commit: bool,
        now: Instant,
    ) -> bool {
        match event {
            InputEvent::KeyUp { stroke } if stroke.key == KeyCode::Escape => {
                std::mem::take(&mut self.held)
            }
            InputEvent::KeyDown { stroke, repeat } => {
                let ending = self.ending.take();
                if stroke.key != KeyCode::Escape || stroke.modifiers.shortcut() {
                    return false;
                }
                if *repeat {
                    return self.held;
                }
                self.held = ending.is_some_and(|(owner, deadline)| {
                    target == Some(owner) && (pending_commit || now < deadline)
                });
                self.held
            }
            _ => false,
        }
    }
}

#[derive(Default)]
struct ImeCache {
    last_ime_allowed: bool,
    events: ImeEventState,
    target: Option<ImeTarget>,
    occupant: Option<OccupantId>,
    ime_session_epoch: u64,
    draining: bool,
    last_ime_purpose: WinitIme,
    last_sent_ime_area: Option<[f64; 4]>,
    escape: ImeEscape,
}

impl ImeCache {
    fn sync_target(
        &mut self,
        target: Option<ImeTarget>,
        query: Option<ImeQuery>,
        mapping: SurfaceMapping,
        mut send: impl FnMut(ImeUpdate),
    ) {
        let target = target.filter(|_| {
            query
                .as_ref()
                .is_some_and(|query| query.purpose != ImePurpose::Password)
        });
        if self.target != target {
            self.ime_session_epoch += 1;
            self.sync(None, 1.0, &mut send);
            self.target = target;
        }
        self.sync_for_window(query, mapping, send);
    }

    fn sync_for_window(
        &mut self,
        query: Option<ImeQuery>,
        mapping: SurfaceMapping,
        send: impl FnMut(ImeUpdate),
    ) {
        let query = query.map(|mut query| {
            query.cursor_area = mapping.physical_rect(query.cursor_area);
            query
        });
        self.sync(query, f64::from(mapping.dpi()).recip(), send);
    }

    fn sync(&mut self, query: Option<ImeQuery>, zoom: f64, mut send: impl FnMut(ImeUpdate)) {
        let purpose = query.as_ref().map(|query| match query.purpose {
            ImePurpose::Password => WinitIme::Password,
            _ => WinitIme::Normal,
        });
        if purpose != Some(WinitIme::Normal) {
            self.events = ImeEventState::AwaitingEnable;
            self.escape.ending = None;
            if std::mem::take(&mut self.last_ime_allowed) {
                send(ImeUpdate::Allowed(false));
            }
            self.invalidate_cursor_area();
        }
        if let Some(purpose) = purpose.filter(|&purpose| self.last_ime_purpose != purpose) {
            send(ImeUpdate::Purpose(purpose));
            self.last_ime_purpose = purpose;
        }
        let Some(query) = query.filter(|query| query.purpose != ImePurpose::Password) else {
            return;
        };
        let reopen = if let ImeEventState::Disabled { needs_reenable, .. } = &mut self.events {
            std::mem::take(needs_reenable)
        } else {
            false
        };
        if reopen || !self.last_ime_allowed {
            send(ImeUpdate::Allowed(true));
            self.last_ime_allowed = true;
        }
        let rect = query.cursor_area;
        let mut area =
            [rect.x, rect.y, rect.width, rect.height].map(|value| f64::from(value) * zoom);
        area[3] = area[3].max(zoom);
        if self.last_sent_ime_area.is_none_or(|last| {
            last.into_iter()
                .zip(area)
                .any(|(before, after)| (before - after).abs() >= zoom)
        }) {
            send(ImeUpdate::CursorArea(area));
            self.last_sent_ime_area = Some(area);
        }
    }

    fn invalidate_cursor_area(&mut self) -> bool {
        self.last_sent_ime_area.take().is_some()
    }

    fn accepts_event(&mut self, event: &Ime) -> bool {
        if !self.last_ime_allowed || self.draining {
            return false;
        }
        let next = match (self.events, event) {
            (_, Ime::Enabled)
            | (ImeEventState::Active, Ime::Preedit(..) | Ime::Commit(_))
            | (
                ImeEventState::Disabled {
                    allow_commit: true, ..
                },
                Ime::Commit(_),
            ) => ImeEventState::Active,
            (ImeEventState::Disabled { .. }, Ime::Preedit(text, _)) if !text.is_empty() => {
                ImeEventState::Active
            }
            (ImeEventState::Active, Ime::Disabled) => ImeEventState::Disabled {
                allow_commit: true,
                needs_reenable: true,
            },
            _ => return false,
        };
        self.events = next;
        true
    }

    fn native_disabled(&mut self, target: ImeTarget) {
        if self.target != Some(target) {
            self.ime_session_epoch += 1;
            if let ImeEventState::Disabled { allow_commit, .. } = &mut self.events {
                *allow_commit = false;
            }
        }
        self.target = Some(target);
        self.invalidate_cursor_area();
    }

    fn stamp(&self, surface: SurfaceId, ui: &HostedSurface) -> Option<ImeSessionStamp> {
        let target = self.target?;
        let occupant = self.occupant?;
        let doc_revision = ui.tree.text_edit(target.node)?.doc_revision();
        (!self.draining
            && self.last_ime_allowed
            && occupant.node == target.node
            && occupant.tree == target.tree
            && occupant.is_live_in(&ui.tree)
            && ImeTarget::current(surface, ui) == Some(target))
        .then_some(ImeSessionStamp {
            surface,
            occupant,
            ime_session_epoch: self.ime_session_epoch,
            doc_revision,
        })
    }

    fn admit_event(
        &mut self,
        surface: SurfaceId,
        ui: &HostedSurface,
        event: &Ime,
    ) -> Option<ImeSessionStamp> {
        let stamp = self.stamp(surface, ui)?;
        self.accepts_event(event).then_some(stamp)
    }

    fn retire(&mut self, mut send: impl FnMut(ImeUpdate)) {
        self.draining |= self.last_ime_allowed;
        if self.target.take().is_some() {
            self.ime_session_epoch += 1;
        }
        self.occupant = None;
        self.escape.ending = None;
        self.sync(None, 1.0, &mut send);
    }

    fn validate_target(
        &mut self,
        active: Option<(SurfaceId, &mut HostedSurface)>,
        send: impl FnMut(ImeUpdate),
    ) -> bool {
        if self.target.is_none()
            || active
                .as_ref()
                .is_some_and(|(surface, ui)| self.stamp(*surface, ui).is_some())
        {
            return false;
        }
        if let Some((_, ui)) = active {
            self.discard_retired_preedit(ui);
        }
        self.retire(send);
        true
    }

    fn settle_target(
        &mut self,
        active: Option<(SurfaceId, &HostedSurface)>,
        query: Option<ImeQuery>,
        mapping: SurfaceMapping,
        send: impl FnMut(ImeUpdate),
    ) {
        if self.draining {
            return;
        }
        let target = active.and_then(|(surface, ui)| ImeTarget::current(surface, ui));
        // A pending layout can temporarily make the candidate rectangle unavailable.
        if target.is_some() && target == self.target && query.is_none() {
            return;
        }
        self.occupant = active.and_then(|(_, ui)| ui.tree.occupant_id(target?.node));
        self.sync_target(target, query, mapping, send);
    }

    fn finish_event_batch(&mut self) -> bool {
        // Winit events carry no IME serial. Drain the disabled input context
        // before enabling a replacement target on a subsequent redraw.
        std::mem::take(&mut self.draining)
    }

    fn discard_retired_preedit(&self, ui: &mut HostedSurface) {
        if let Some(target) = self.target
            && self.occupant.is_some_and(|id| id.is_live_in(&ui.tree))
            && ui.tree.text_ime_epoch(target.node) == Some(target.epoch)
        {
            let _ = ui.tree.discard_text_preedit(ui.root, target.node);
        }
    }

    fn disable_editor(&mut self, target: ImeTarget, ui: &mut HostedSurface, os: &str) {
        let _ = ui.tree.discard_text_preedit(ui.root, target.node);
        if native_ime_consumes_terminating_key(os, &Ime::Disabled) {
            ui.tree.finish_ime_key_sequence(ui.root);
        }
        if let Some(target) = ImeTarget::current(target.surface, ui) {
            self.native_disabled(target);
        }
    }

    fn owns_key(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
        now: Instant,
    ) -> bool {
        let target = self
            .escape
            .ending
            .and_then(|_| ImeTarget::current(surface, ui));
        let pending_commit = target.is_some_and(|target| ui.tree.text_commit_is_ime(target.node));
        if !self.escape.consume(target, event, pending_commit, now) {
            return false;
        }
        if matches!(event, InputEvent::KeyDown { repeat: false, .. }) {
            if let Some(target) = target {
                let _ = ui.tree.discard_text_preedit(ui.root, target.node);
            }
            ui.tree.finish_ime_key_sequence(ui.root);
        }
        true
    }
}

#[cfg(test)]
mod ime_session_tests {
    mod recycle;

    use fret_core::{FocusMode, NodeKind, NodeStyle, UiTree, text::TextLayoutCache};

    use super::*;
    use crate::session::input::surface_input;

    const SURFACE: SurfaceId = SurfaceId::ROOT;

    fn editors() -> (HostedSurface, TextLayoutCache, [NodeId; 2]) {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let editors = ["first", "second"].map(|label| {
            let editor = tree
                .spawn_child(
                    root,
                    NodeKind::Text(label.into()),
                    NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
                )
                .unwrap();
            tree.set_text_input(editor, Some(Default::default()));
            editor
        });
        tree.set_focus(Some(editors[0]));
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut text = TextLayoutCache::new();
        assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        ui.layout(
            SurfaceCoordinates::new([240, 80], 1.0, 1.0).surface(),
            &mut text,
        );
        (ui, text, editors)
    }

    fn settle(
        cache: &mut ImeCache,
        ui: &HostedSurface,
        text: &mut TextLayoutCache,
    ) -> Vec<ImeUpdate> {
        let mut updates = Vec::new();
        cache.settle_target(
            Some((SURFACE, ui)),
            ui.tree.ime_query(ui.root, text),
            SurfaceCoordinates::new([240, 80], 1.0, 1.0).mapping(),
            |update| updates.push(update),
        );
        updates
    }

    fn enable(cache: &mut ImeCache, ui: &mut HostedSurface) -> ImeSessionStamp {
        let stamp = cache.admit_event(SURFACE, ui, &Ime::Enabled).unwrap();
        ui.tree.resume_text_ime(ui.root, stamp.occupant.node);
        stamp
    }

    #[test]
    fn native_ime_rejects_passwords_including_after_switching_from_a_public_editor() {
        use fret_core::text::TextEditConfig;

        let (mut ui, mut text, [public, password]) = editors();
        ui.tree.set_text_input(
            password,
            Some(TextEditConfig::default().with(|config| {
                config.ime_purpose = ImePurpose::Password;
            })),
        );
        let mut cache = ImeCache::default();
        assert!(settle(&mut cache, &ui, &mut text).contains(&ImeUpdate::Allowed(true)));
        let _ = enable(&mut cache, &mut ui);
        let commit = Ime::Commit("native composition".into());
        let preedit = Ime::Preedit("native composition".into(), None);
        assert!(cache.admit_event(SURFACE, &ui, &commit).is_some());

        assert!(ui.tree.set_focus_in(ui.root, password));
        let revision = ui.tree.text_edit(password).unwrap().doc_revision();
        let mut updates = Vec::new();
        assert!(cache.validate_target(Some((SURFACE, &mut ui)), |update| updates.push(update)));
        assert_eq!(updates, [ImeUpdate::Allowed(false)]);
        assert!(cache.finish_event_batch());
        let updates = settle(&mut cache, &ui, &mut text);
        assert!(!updates.contains(&ImeUpdate::Allowed(true)));
        assert!(cache.target.is_none());
        for event in [&Ime::Enabled, &preedit, &commit, &Ime::Disabled, &commit] {
            assert!(cache.admit_event(SURFACE, &ui, event).is_none());
        }
        assert_eq!(ui.tree.focused(), Some(password));
        assert!(ui.tree.is_text_editing(password));
        assert_eq!(
            ui.tree.text_edit(password).unwrap().doc_revision(),
            revision
        );
        assert!(ui.tree.text_edit(password).unwrap().draft() == "second");
        assert!(ui.tree.marked_range_utf16(password).is_none());

        assert!(ui.tree.set_focus_in(ui.root, public));
        assert!(settle(&mut cache, &ui, &mut text).contains(&ImeUpdate::Allowed(true)));
        assert_eq!(enable(&mut cache, &mut ui).occupant.node, public);
    }

    #[test]
    fn standalone_native_ime_commit_is_bound_to_the_admitted_document() {
        let (mut ui, mut text, [editor, _]) = editors();
        let mut cache = ImeCache::default();
        settle(&mut cache, &ui, &mut text);
        enable(&mut cache, &mut ui);
        let commit = Ime::Commit("🐱".into());
        let admitted = cache.admit_event(SURFACE, &ui, &commit).unwrap();
        let ime_epoch = ui.tree.text_ime_epoch(editor);

        assert!(ui.tree.set_text_selection_utf16(editor, [0, 2]));
        assert_eq!(ui.tree.text_ime_epoch(editor), ime_epoch);
        let current = cache.stamp(SURFACE, &ui).unwrap();
        assert_eq!(current.occupant, admitted.occupant);
        assert_eq!(current.ime_session_epoch, admitted.ime_session_epoch);
        assert_ne!(current, admitted);

        assert_eq!(cache.admit_event(SURFACE, &ui, &commit), Some(current));
        assert!(surface_input(&mut ui, &ime_input(commit).unwrap(), |_| None).consumed);
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "🐱rst");
    }

    #[test]
    fn native_ime_commit_revalidates_after_preflush_and_interception() {
        use crate::session::{HostApp, frame_input, input::prepare_native_input};
        use fret_base::UiSurfaceRuntime;

        struct App {
            editor: NodeId,
            change_in_flush: bool,
            change_in_intercept: bool,
            intercepts: usize,
        }

        impl HostApp for App {
            fn flush_surface_mounts(
                &mut self,
                surface: SurfaceId,
                runtime: &mut UiSurfaceRuntime<'_>,
            ) -> Result<(), fret_data::BlueprintError> {
                if self.change_in_flush {
                    assert!(
                        runtime
                            .frame
                            .tree
                            .set_text_selection_utf16(self.editor, [0, 2])
                    );
                }
                runtime.flush(self.frame_mounts(surface))
            }

            fn intercept_input(
                &mut self,
                _: SurfaceId,
                ui: &mut HostedSurface,
                _: &InputEvent,
            ) -> bool {
                self.intercepts += 1;
                if self.change_in_intercept {
                    assert!(ui.tree.set_text_selection_utf16(self.editor, [0, 2]));
                }
                false
            }
        }

        for (change_in_flush, change_in_intercept) in [(true, false), (false, true), (false, false)]
        {
            let (mut ui, mut text, [editor, _]) = editors();
            let mut cache = ImeCache::default();
            settle(&mut cache, &ui, &mut text);
            enable(&mut cache, &mut ui);
            let ime = Ime::Commit("X".into());
            let stamp = cache.admit_event(SURFACE, &ui, &ime).unwrap();
            let sample = ime_input(ime).unwrap().into();
            let input = frame_input(
                ui.root,
                SurfaceCoordinates::new([240, 80], 1.0, 1.0).surface(),
                0.0,
            );
            let mut app = App {
                editor,
                change_in_flush,
                change_in_intercept,
                intercepts: 0,
            };
            let admitted = prepare_native_input(
                &mut ui,
                (SURFACE, Some(input)),
                &sample,
                &mut text,
                &mut app,
                |ui| cache.stamp(SURFACE, ui) == Some(stamp),
                |app, ui| app.intercept_input(SURFACE, ui, &sample.event),
            )
            .unwrap();
            assert_eq!(app.intercepts, usize::from(!change_in_flush));
            assert_eq!(
                admitted,
                (!change_in_flush && !change_in_intercept).then_some(false)
            );
            if admitted.is_some() {
                assert!(surface_input(&mut ui, &sample.event, |_| None).consumed);
                assert!(ui.tree.text_edit(editor).unwrap().draft().contains('X'));
            } else {
                assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "first");
                assert_eq!(
                    cache.stamp(SURFACE, &ui).unwrap().ime_session_epoch,
                    stamp.ime_session_epoch
                );
            }
        }
    }

    #[test]
    fn changing_editors_and_refocusing_retires_admitted_and_unstamped_commits() {
        let (mut ui, mut text, [first, second]) = editors();
        let mut cache = ImeCache::default();
        let late = Ime::Commit("late".into());
        let late_preedit = Ime::Preedit("late".into(), None);
        assert!(settle(&mut cache, &ui, &mut text).contains(&ImeUpdate::Allowed(true)));
        let initial = enable(&mut cache, &mut ui);
        assert_eq!(cache.admit_event(SURFACE, &ui, &late), Some(initial));

        for target in [second, first] {
            ui.tree.set_focus(Some(target));
            assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
            let mut updates = Vec::new();
            assert!(cache.validate_target(Some((SURFACE, &mut ui)), |update| updates.push(update)));
            assert_eq!(updates, [ImeUpdate::Allowed(false)]);
            assert!(settle(&mut cache, &ui, &mut text).is_empty());
            assert!(cache.admit_event(SURFACE, &ui, &Ime::Enabled).is_none());
            assert!(cache.admit_event(SURFACE, &ui, &late).is_none());

            assert!(cache.finish_event_batch());
            assert!(settle(&mut cache, &ui, &mut text).contains(&ImeUpdate::Allowed(true)));
            assert!(cache.admit_event(SURFACE, &ui, &late_preedit).is_none());
            assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
            let stamp = enable(&mut cache, &mut ui);
            assert_eq!(stamp.occupant.node, target);
            assert_ne!(cache.stamp(SURFACE, &ui), Some(initial));
        }

        let reopened = cache.stamp(SURFACE, &ui).unwrap();
        assert_eq!(reopened.occupant, initial.occupant);
        assert!(reopened.ime_session_epoch > initial.ime_session_epoch);
        let fresh = Ime::Commit("fresh".into());
        assert_eq!(cache.admit_event(SURFACE, &ui, &fresh), Some(reopened));
        assert!(surface_input(&mut ui, &ime_input(fresh).unwrap(), |_| None).consumed);
        assert!(ui.tree.text_edit(first).unwrap().draft().contains("fresh"));
        assert_eq!(ui.tree.text_edit(second).unwrap().draft(), "second");
    }

    #[test]
    fn recycled_editor_slot_rejects_its_previous_occupants_commit() {
        let (mut ui, mut text, [node, _]) = editors();
        let mut cache = ImeCache::default();
        settle(&mut cache, &ui, &mut text);
        let initial = enable(&mut cache, &mut ui);
        let late = Ime::Commit("retired".into());
        assert_eq!(cache.admit_event(SURFACE, &ui, &late), Some(initial));

        ui.tree.retire_occupant(node).unwrap();
        assert_eq!(ui.tree.focused(), Some(node));
        assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
        let mut updates = Vec::new();
        assert!(cache.validate_target(Some((SURFACE, &mut ui)), |update| updates.push(update)));
        assert_eq!(updates, [ImeUpdate::Allowed(false)]);

        assert!(cache.finish_event_batch());
        ui.tree.set_text_editing(node, true);
        settle(&mut cache, &ui, &mut text);
        assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
        assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "first");

        let current = enable(&mut cache, &mut ui);
        assert_eq!(current.occupant.node, initial.occupant.node);
        assert_ne!(current.occupant.epoch, initial.occupant.epoch);
        assert!(current.ime_session_epoch > initial.ime_session_epoch);
        assert_ne!(cache.stamp(SURFACE, &ui), Some(initial));
        let fresh = Ime::Commit("replacement".into());
        assert_eq!(cache.admit_event(SURFACE, &ui, &fresh), Some(current));
        assert!(surface_input(&mut ui, &ime_input(fresh).unwrap(), |_| None).consumed);
        assert!(
            ui.tree
                .text_edit(node)
                .unwrap()
                .draft()
                .contains("replacement")
        );
    }
}

records! {
    pub(super) struct NativeWindow {
        pub(super) window: Arc<Window>, pub(super) gpu: Option<WindowGpu>, inner_size: PhysicalSize<u32>,
        #[cfg(feature = "backend-cpu")]
        pub(super) cpu: Option<WindowCpu>,
        surface_dirty: bool,
        pub(super) options: WindowOptions,
        pub(super) coordinates: SurfaceCoordinates, pub(super) accesskit: Adapter,
        pub(super) environment: HostEnvironment,
        safe_area: fret_core::layout::Edges<f32>, root_font_size: f32,
        pub(super) revealed: bool, pub(super) occluded: bool,
        pub(super) a11y: Accessibility, pub(super) modifiers: NativeModifiers,
        pub(super) semantic_flush: bool,
        pub(super) cursor: Option<PhysicalPosition<f64>>, pub(super) lock: LockOwner, pub(super) frame: Option<Instant>,
        pub(super) cursor_outside: bool,
        pub(super) trackpad: TrackpadHandoff,
        #[cfg(target_os = "windows")]
        pub(super) fractional_wheel: super::input::FractionalWheelTail,
        pub(super) caret_clock: CaretClock,
        ime: ImeCache,
        pub(super) pane_placement: Option<fret_dockspace::PanePlacement>,
        pub(super) dock_mapping: Option<SurfaceMapping>,
        pub(super) dock_escape: bool,
        ui_cursor: CursorIcon,
        pub(super) dock_cursor: Option<CursorIcon>,
        lock_cursor_visible: bool,
        pub(super) scrub_mapping: Option<SurfaceMapping>,
        pub(super) scrub_press: Option<super::input::PhysicalPress>,
        pub(super) touches: TouchPositions,
        pub(super) files: FileDrag,
        pub(super) popup: Option<PopupWindow>,
        pub(super) in_tree_popups: InTreePopups,
        pub(super) extracted: Option<SurfacePaintIdentity>, pub(super) retiring: bool, pub(super) active: Option<SurfaceId>,
        pub(super) pending: Option<SurfaceId>,
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        pub(super) focused_at: Option<Instant>,
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        pub(super) cursor_entered: bool,
    }
}

impl NativeWindow {
    accessors! {
        fn new(window: Arc<Window>, accesskit: Adapter, options: WindowOptions) -> Self = {
            let inner_size = window.inner_size();
            let coordinates = SurfaceCoordinates::new([inner_size.width, inner_size.height], window.scale_factor(), 1.0)
                .with_policy(options.scale_policy, options.scale_snap);
            let mut environment = HostEnvironment::native(&window, None, None);
            environment.theme = options.theme.or(environment.theme);
            Self {
                environment, options,
                safe_area: Default::default(),
                root_font_size: fret_core::layout::ViewportMetrics::new([0.0; 2]).root_font_size,
                revealed: false, occluded: false,
                window, gpu: None, inner_size, surface_dirty: false, coordinates, accesskit,
                #[cfg(feature = "backend-cpu")]
                cpu: None,
                a11y: Accessibility::default(),
                semantic_flush: false,
                modifiers: NativeModifiers::default(), cursor: None, lock: LockOwner::None,
                cursor_outside: false, trackpad: TrackpadHandoff::default(),
                #[cfg(target_os = "windows")]
                fractional_wheel: super::input::FractionalWheelTail::default(),
                caret_clock: CaretClock::new(Instant::now()), ime: ImeCache::default(),
                pane_placement: None, dock_mapping: None, dock_escape: false,
                ui_cursor: CursorIcon::Default,
                dock_cursor: None,
                lock_cursor_visible: true,
                scrub_mapping: None,
                scrub_press: None,
                touches: TouchPositions::default(),
                files: FileDrag::default(),
                popup: None,
                in_tree_popups: InTreePopups::default(),
                frame: None, extracted: None, retiring: false, active: None, pending: None,
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                focused_at: None,
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                cursor_entered: false,
            }
        };
    }

    pub(super) fn show(
        &mut self,
        surface: Option<SurfaceId>,
        surfaces: &mut Surfaces,
        now: Instant,
    ) -> Option<SurfaceId> {
        if self.active == surface {
            if surface.is_none() {
                self.clear_accessibility();
            }
            return self.active;
        }
        let mut previous_ui = self.active_surface(surfaces).map(|(_, ui)| ui);
        self.in_tree_popups.close_all(previous_ui.as_deref_mut());
        if let Some(ui) = previous_ui {
            self.ime.discard_retired_preedit(ui);
            self.caret_clock.tick(ui, now);
        } else {
            self.caret_clock = CaretClock::new(now);
        }
        self.invalidate_ime_session();
        self.a11y.reset();
        if self.dock_mapping.is_none() {
            self.touches.clear();
            self.files = FileDrag::default();
            let _ = self.trackpad.retire(now);
        }
        self.pane_placement = None;
        self.set_lock(LockOwner::None);
        let previous = std::mem::replace(&mut self.active, surface);
        self.semantic_flush = false;
        if surface.is_none() {
            self.clear_accessibility();
        }
        previous
    }

    fn clear_accessibility(&mut self) {
        self.a11y
            .clear_window_if_active(|update| self.accesskit.update_if_active(update));
    }

    pub(super) fn publish_accessibility(
        &mut self,
        ui: Option<&mut HostedSurface>,
        text: &mut fret_core::text::TextLayoutCache,
    ) {
        publish_accessibility(&mut self.a11y, ui, self.coordinates, text, |update| {
            self.accesskit.update_if_active(update);
        });
    }

    pub(super) fn active_surface<'a>(
        &self,
        surfaces: &'a mut Surfaces,
    ) -> Option<(SurfaceId, &'a mut HostedSurface)> {
        let surface = self.active?;
        Some((surface, &mut surfaces.get_mut(&surface)?.0))
    }

    pub(super) fn set_modifiers(&mut self, modifiers: NativeModifiers, surfaces: &mut Surfaces) {
        self.modifiers = modifiers;
        if let Some((_, ui)) = self.active_surface(surfaces) {
            ui.tree.set_input_modifiers(input_modifiers(modifiers));
        }
    }

    pub(super) fn resize(&mut self, gpu: Option<&SharedGpuContext>, size: PhysicalSize<u32>) {
        self.inner_size = size;
        let limit = gpu.map_or(u32::MAX, |gpu| gpu.device.limits().max_texture_dimension_2d);
        let pixels = clamped_pixels(size, limit);
        if self.coordinates.pixels != pixels {
            self.coordinates.pixels = pixels;
            self.extracted = None;
            self.surface_dirty = true;
            #[cfg(feature = "backend-cpu")]
            if let Some(cpu) = &mut self.cpu {
                cpu.invalidate();
            }
        }
        if !pixels.contains(&0) {
            self.window.request_redraw();
        }
    }

    pub(super) fn refresh_surface(&mut self, gpu: &SharedGpuContext) {
        self.surface_dirty = true;
        self.resize(Some(gpu), self.window.inner_size());
    }

    pub(super) fn configure_surface(&mut self, gpu: &SharedGpuContext) {
        let [width, height] = self.coordinates.pixels;
        if self.surface_dirty
            && width != 0
            && height != 0
            && let Some(graphics) = &mut self.gpu
            && gpu
                .errors
                .if_live(|| {
                    graphics.config.width = width;
                    graphics.config.height = height;
                    graphics.surface.configure(&gpu.device, &graphics.config);
                })
                .is_some()
        {
            self.surface_dirty = false;
        }
    }

    pub(super) fn scale_factor_changed(
        &mut self,
        scale_factor: f64,
        mut inner_size_writer: InnerSizeWriter,
        limit: Option<u32>,
    ) {
        let limit = if let Some(popup) = &mut self.popup {
            popup.dpi_resize_pending = true;
            None
        } else {
            limit.filter(|_| {
                !self.window.is_maximized()
                    && self.window.fullscreen().is_none()
                    && self.window.is_minimized() != Some(true)
            })
        };
        if let Some(size) = self
            .coordinates
            .change_dpi(scale_factor, self.inner_size, limit)
        {
            // Winit applies the request after the callback. Configure on the actual Resized event.
            let _ = inner_size_writer.request_inner_size(size);
        }
        self.invalidate_ime_area();
        self.extracted = None;
        self.window.request_redraw();
    }

    pub(super) fn install_gpu(&mut self, graphics: WindowGpu, size: PhysicalSize<u32>) {
        self.inner_size = size;
        self.coordinates.pixels = configured_pixels(size, &graphics.config);
        self.gpu = Some(graphics);
        self.surface_dirty = false;
        self.extracted = None;
        self.window.request_redraw();
    }

    pub(super) fn frame_input(&self, ui: &HostedSurface, dt: f32) -> SurfaceFrameInput {
        if let Some(pane) = self.pane_placement {
            return self.pane_input(pane, ui, dt, 0, self.input_mapping());
        }
        let mapping = self.coordinates.mapping_with_safe_area(self.safe_area);
        let mut input = frame_input(ui.root, mapping.render_surface(), dt).with_mapping(mapping);
        input.viewport.root_font_size = self.root_font_size;
        if self.popup.is_some() {
            input.root_sizing = fret_core::layout::RootSizing::Pane;
        }
        input
    }

    pub(super) fn pane_input(
        &self,
        pane: fret_dockspace::PanePlacement,
        ui: &HostedSurface,
        dt: f32,
        epoch: u64,
        mapping: SurfaceMapping,
    ) -> SurfaceFrameInput {
        let scale = mapping.scale();
        let size = [
            pane.layout_bounds.width * scale,
            pane.layout_bounds.height * scale,
        ];
        let local = SurfaceMapping::new(
            size,
            fret_render::Rect::new(0.0, 0.0, size[0], size[1]),
            mapping.dpi(),
            scale,
            [0.0; 4],
        );
        let mut input = pane
            .frame_input(ui.root, local.render_surface(), dt, epoch)
            .with_mapping(local);
        input.viewport.root_font_size = self.root_font_size;
        input
    }

    pub(super) fn sync_surface_environment(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        app: &mut impl super::HostApp,
        input: &mut SurfaceFrameInput,
    ) {
        self.safe_area = self
            .environment
            .sync(surface, ui, app, input, self.coordinates);
        self.root_font_size = input.viewport.root_font_size;
    }

    pub(super) fn point(&self, cursor: PhysicalPosition<f64>) -> Option<[f32; 2]> {
        self.input_mapping()
            .hit_point([cursor.x as f32, cursor.y as f32])
    }

    pub(super) fn input_mapping(&self) -> SurfaceMapping {
        self.dock_mapping
            .unwrap_or_else(|| self.coordinates.mapping())
    }

    pub(super) fn set_ui_cursor(&mut self, icon: CursorIcon) -> bool {
        if self.ui_cursor == icon {
            return false;
        }
        let previous = self.effective_cursor();
        self.ui_cursor = icon;
        self.sync_cursor(previous);
        true
    }

    pub(super) fn set_dock_cursor(&mut self, icon: Option<CursorIcon>) {
        let previous = self.effective_cursor();
        self.dock_cursor = icon;
        self.sync_cursor(previous);
    }

    fn effective_cursor(&self) -> CursorIcon {
        self.dock_cursor.unwrap_or(self.ui_cursor)
    }

    fn sync_cursor(&self, previous: CursorIcon) {
        let icon = self.effective_cursor();
        if previous == icon {
            return;
        }
        if let Some(cursor) = cursor_icon(icon) {
            self.window.set_cursor(cursor);
        }
        self.window
            .set_cursor_visible(self.lock_cursor_visible && icon != CursorIcon::None);
    }

    pub(super) fn reveal_on_present(&mut self) {
        if !self.revealed {
            self.revealed = true;
            if self.window.is_visible() != Some(true) {
                self.window.set_visible(true);
            }
        }
    }

    pub(super) fn pointer_lock(
        &mut self,
        request: bool,
        hide_cursor: bool,
        fallback: PointerCaptureFallback,
    ) -> bool {
        if !matches!(self.lock, LockOwner::None | LockOwner::FretWidget) {
            return !request;
        }
        if !request {
            self.set_lock(LockOwner::None);
            return true;
        }
        if self.scrub_mapping.is_some() && self.lock == LockOwner::None {
            return true;
        }
        if self.set_lock_with_cursor(LockOwner::FretWidget, hide_cursor) {
            return true;
        }
        if fallback == PointerCaptureFallback::Retain {
            self.scrub_mapping = Some(self.input_mapping());
            return true;
        }
        false
    }

    pub(super) fn set_lock(&mut self, owner: LockOwner) -> bool {
        self.set_lock_with_cursor(owner, true)
    }

    fn set_lock_with_cursor(&mut self, owner: LockOwner, hide_widget_cursor: bool) -> bool {
        let cursor = self.effective_cursor();
        let applied = apply_cursor_lock(
            &mut self.lock,
            owner,
            hide_widget_cursor,
            |mode| self.window.set_cursor_grab(mode).is_ok(),
            |visible| {
                self.lock_cursor_visible = visible;
                self.window
                    .set_cursor_visible(visible && cursor != CursorIcon::None);
            },
        );
        if owner == LockOwner::None {
            self.scrub_mapping = None;
            self.scrub_press = None;
            if !applied {
                self.window.set_cursor_visible(true);
            }
        } else if owner == LockOwner::FretWidget && applied && self.scrub_mapping.is_none() {
            self.scrub_mapping = Some(self.input_mapping());
        }
        applied
    }

    pub(super) fn settle_ime(
        &mut self,
        mut ui: Option<&mut HostedSurface>,
        text: &mut fret_core::text::TextLayoutCache,
    ) {
        self.validate_ime_session(ui.as_deref_mut());
        if self.ime.draining {
            return;
        }
        let active = self.active.zip(ui.as_deref()).filter(|_| !self.retiring);
        let query = active.and_then(|(surface, ui)| {
            let target = ImeTarget::current(surface, ui);
            ui.tree.ime_query(ui.root, text).and_then(|mut query| {
                if target.is_none() && query.purpose != ImePurpose::Password {
                    return None;
                }
                if let Some(pane) = self.pane_placement {
                    query.cursor_area.x += pane.layout_bounds.x;
                    query.cursor_area.y += pane.layout_bounds.y;
                }
                Some(query)
            })
        });
        let mapping = self.input_mapping();
        let window = &self.window;
        self.ime.settle_target(active, query, mapping, |update| {
            send_ime_update(window, update)
        });
    }

    pub(super) fn validate_ime_session(&mut self, ui: Option<&mut HostedSurface>) {
        let active = self.active.zip(ui).filter(|_| !self.retiring);
        let window = &self.window;
        if self
            .ime
            .validate_target(active, |update| send_ime_update(window, update))
        {
            self.window.request_redraw();
        }
    }

    pub(super) fn invalidate_ime_session(&mut self) {
        let window = &self.window;
        self.ime.retire(|update| send_ime_update(window, update));
    }

    pub(super) fn retire_ime_session(&mut self, ui: Option<&mut HostedSurface>) {
        if let Some(ui) = ui {
            self.ime.discard_retired_preedit(ui);
        }
        self.invalidate_ime_session();
    }

    pub(super) fn finish_ime_event_batch(&mut self) {
        if self.ime.finish_event_batch() && self.active.is_some() {
            self.window.request_redraw();
        }
    }

    pub(super) fn clear_ime_escape_handoff(&mut self) {
        self.ime.escape.ending = None;
    }

    pub(super) fn ime_owns_key(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> bool {
        self.validate_ime_session(Some(ui));
        let owned = self.ime.owns_key(surface, ui, event, Instant::now());
        if owned {
            self.validate_ime_session(Some(ui));
        }
        owned
    }

    pub(super) fn matches_ime_session(&self, stamp: ImeSessionStamp, ui: &HostedSurface) -> bool {
        self.active == Some(stamp.surface) && self.ime.stamp(stamp.surface, ui) == Some(stamp)
    }

    pub(super) fn matches_ime_owner(&self, stamp: ImeSessionStamp, ui: &HostedSurface) -> bool {
        self.active == Some(stamp.surface)
            && self.ime.stamp(stamp.surface, ui).is_some_and(|current| {
                current.occupant == stamp.occupant
                    && current.ime_session_epoch == stamp.ime_session_epoch
            })
    }

    pub(super) fn ime_event(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        event: Ime,
    ) -> Option<(InputEvent, ImeSessionStamp)> {
        self.validate_ime_session(Some(ui));
        let stamp = self.ime.admit_event(surface, ui, &event)?;
        let target = self.ime.target?;
        self.ime.escape.observe(
            target,
            &event,
            ui.tree.marked_range_utf16(target.node).is_some(),
            Instant::now(),
            std::env::consts::OS,
        );
        match event {
            Ime::Enabled => {
                ui.tree.resume_text_ime(ui.root, target.node);
                self.invalidate_ime_area();
                self.window.request_redraw();
                None
            }
            Ime::Disabled => {
                self.ime.disable_editor(target, ui, std::env::consts::OS);
                self.window.request_redraw();
                None
            }
            _ => ime_input(event).map(|event| (event, stamp)),
        }
    }

    pub(super) fn invalidate_ime_area(&mut self) -> bool {
        self.ime.invalidate_cursor_area()
    }
}

fn send_ime_update(window: &Window, update: ImeUpdate) {
    match update {
        ImeUpdate::Allowed(allowed) => window.set_ime_allowed(allowed),
        ImeUpdate::Purpose(purpose) => window.set_ime_purpose(purpose),
        ImeUpdate::CursorArea(area) => set_ime_area(window, area),
    }
}

fn set_ime_area(window: &Window, [x, y, width, height]: [f64; 4]) {
    window.set_ime_cursor_area(LogicalPosition::new(x, y), LogicalSize::new(width, height));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PointerCaptureFallback {
    Cancel,
    Retain,
}

pub(super) fn apply_cursor_lock(
    current: &mut LockOwner,
    owner: LockOwner,
    hide_widget_cursor: bool,
    mut grab: impl FnMut(CursorGrabMode) -> bool,
    set_visible: impl FnOnce(bool),
) -> bool {
    let visible = match owner {
        LockOwner::None => true,
        LockOwner::FretWidget => !hide_widget_cursor,
        LockOwner::EngineFpsLook | LockOwner::EngineCameraOrbit => false,
    };
    if owner == *current {
        if owner == LockOwner::FretWidget {
            set_visible(visible);
        }
        return true;
    }
    if *current != LockOwner::None && owner != LockOwner::None {
        return false;
    }
    let grabbed = if owner == LockOwner::None {
        grab(CursorGrabMode::None)
    } else {
        grab(CursorGrabMode::Locked) || grab(CursorGrabMode::Confined)
    };
    if grabbed || owner == LockOwner::None {
        set_visible(visible);
        *current = owner;
    }
    grabbed
}

#[test]
fn failed_native_cursor_release_still_clears_ownership_and_reveals_the_cursor() {
    let mut owner = LockOwner::FretWidget;
    let mut visible = false;
    let mut grab_modes = Vec::new();
    assert!(!apply_cursor_lock(
        &mut owner,
        LockOwner::None,
        true,
        |mode| {
            grab_modes.push(mode);
            false
        },
        |show| visible = show,
    ));
    assert_eq!(grab_modes, [CursorGrabMode::None]);
    assert_eq!(owner, LockOwner::None);
    assert!(visible);
}

pub(super) fn publish_accessibility(
    bridge: &mut Accessibility,
    ui: Option<&mut HostedSurface>,
    coordinates: SurfaceCoordinates,
    text: &mut fret_core::text::TextLayoutCache,
    deliver: impl FnMut(&mut dyn FnMut() -> accesskit::TreeUpdate),
) {
    let Some(ui) = ui else {
        bridge.clear_window_if_active(deliver);
        return;
    };
    let target = GraftTarget {
        tree_id: ui.tree_id,
        scale: coordinates.scale(),
    };
    bridge.update_if_active(&ui.tree, ui.root, text, target, deliver);
}

pub(super) type Windows = HashMap<HostWindowId, NativeWindow>;
pub(super) fn live_window(windows: &mut Windows, id: HostWindowId) -> Option<&mut NativeWindow> {
    windows.get_mut(&id).filter(|window| !window.retiring)
}

records! {
    // AppKit can keep delivering the drag to its press window. Ask it which view a new press would hit.
    #[cfg(target_os = "macos")]
    pub(super) fn native_drop_target(host: &HostSession, _source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use objc2_app_kit::{NSApplication, NSEvent, NSWindow};
        use objc2_foundation::MainThreadMarker;
        let main = MainThreadMarker::new()?;
        let cursor = NSEvent::mouseLocation();
        let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(cursor, 0, main);
        let native = NSApplication::sharedApplication(main).windowWithWindowNumber(number)?;
        let view = native.contentView()?;
        let address = std::ptr::from_ref(&*view).cast_mut().cast();
        let (&id, window) = host.windows.iter().find(|(_, w)| !w.retiring && matches!(
            w.window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::AppKit(handle)) if handle.ns_view.as_ptr() == address,
        ))?;
        let point = view.convertPoint_fromView(native.convertPointFromScreen(cursor), None);
        let scale = window.window.scale_factor();
        let y = if view.isFlipped() { point.y } else { view.bounds().size.height - point.y };
        Some((id, PhysicalPosition::new(point.x * scale, y * scale)))
    }
    #[cfg(target_os = "windows")]
    pub(super) fn native_drop_target(host: &HostSession, _source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use winsafe::{GetCursorPos, HWND};
        let cursor = GetCursorPos().ok()?;
        let native = HWND::WindowFromPoint(cursor)?;
        let (&id, _) = host.windows.iter().find(|(_, w)| !w.retiring && matches!(
            w.window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::Win32(handle)) if handle.hwnd.get() == native.ptr() as isize,
        ))?;
        let point = native.ScreenToClient(cursor).ok()?;
        Some((id, PhysicalPosition::new(f64::from(point.x), f64::from(point.y))))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    pub(super) fn native_drop_target(host: &HostSession, source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        #[cfg(target_os = "linux")]
        if let Some(((connection, screen), _)) = host.x11.get().as_deref().zip(host.windows.get(&source)
            .and_then(|window| super::files::xid(&window.window))) {
            use x11rb::connection::Connection;
            let mut native = connection.setup().roots.get(*screen)?.root;
            for _ in 0..32 {
                let pointer = host.x11.query_pointer(native)?;
                if let Some((&id, _)) = host.windows.iter().find(|(_, window)|
                    !window.retiring && super::files::xid(&window.window) == Some(native)) {
                    return pointer.same_screen.then(|| (id, PhysicalPosition::new(pointer.win_x.into(), pointer.win_y.into())));
                }
                if pointer.child == 0 || !pointer.same_screen { return None; }
                native = pointer.child;
            }
            return None;
        }
        let observed = host.cursor_window?;
        let window = host.windows.get(&observed).filter(|w| !w.retiring && w.window.is_minimized() != Some(true))?;
        let cursor = window.cursor?;
        let observed_hit = (window.cursor_entered && in_client(cursor, window.coordinates.pixels)).then_some((observed, cursor));
        if observed != source && observed_hit.is_some() {
            return observed_hit;
        }
        let origin = |window: &Window| window.inner_position().or_else(|error| {
            if window.is_decorated() { Err(error) } else { window.outer_position() }
        }).ok();
        let Some(from) = origin(&window.window) else { return observed_hit };
        host.windows.iter().filter_map(|(&id, window)| {
            if id == source || window.retiring || window.active.is_none() { return None; }
            let to = origin(&window.window)?;
            let point = PhysicalPosition::new(
                cursor.x + f64::from(from.x) - f64::from(to.x),
                cursor.y + f64::from(from.y) - f64::from(to.y),
            );
            let size = window.window.inner_size();
            (in_client(point, [size.width, size.height]) && window.window.is_minimized() != Some(true))
                .then_some((id, point, window.focused_at))
        }).max_by_key(|(id, _, focused_at)| (*focused_at, id.0)).map(|(id, point, _)| (id, point)).or(observed_hit)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn in_client(cursor: PhysicalPosition<f64>, [width, height]: [u32; 2]) -> bool {
        (0.0..f64::from(width)).contains(&cursor.x) && (0.0..f64::from(height)).contains(&cursor.y)
    }
}

// AccessKit requires every window to start hidden until its adapter is attached.
// - On macOS, wgpu 30 checks NSWindow occlusionState and returns SurfaceError::Occluded while
//   hidden, so the window must be revealed immediately after attaching AccessKit.
// - On Windows, winit delivers `RedrawRequested` exclusively from `WM_PAINT` via
//   `RedrawWindow(..., RDW_INTERNALPAINT)`, and Win32 does not dispatch `WM_PAINT` to a hidden
//   (`!WS_VISIBLE`) window, which would deadlock waiting for the first presented frame.
//   (`winit` still honors `.with_active(false)` via `SW_SHOWNOACTIVATE` for popups.)
pub(super) const DEFER_WINDOW_REVEAL: bool = !cfg!(any(target_os = "macos", target_os = "windows"));

pub(super) fn window_attributes(config: &HostConfig) -> WindowAttributes {
    let mut attributes = Window::default_attributes()
        .with_title(&config.title)
        .with_visible(false)
        .with_resizable(config.resizable)
        .with_decorations(config.decorations)
        .with_transparent(config.transparent)
        .with_theme(config.theme)
        .with_inner_size(LogicalSize::new(config.width, config.height));
    if let Some([width, height]) = config.min_size {
        attributes = attributes.with_min_inner_size(LogicalSize::new(width, height));
    }
    if let Some([width, height]) = config.max_size {
        attributes = attributes.with_max_inner_size(LogicalSize::new(width, height));
    }
    if let Some([x, y]) = config.position {
        return attributes.with_position(PhysicalPosition::new(x, y));
    }
    attributes
}

#[cfg(target_os = "macos")]
fn allow_fullscreen_auxiliary(window: &Window) {
    use objc2_app_kit::{NSApplication, NSWindowCollectionBehavior};
    use objc2_foundation::MainThreadMarker;

    let (Some(main), Ok(handle)) = (MainThreadMarker::new(), window.window_handle()) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    let windows = NSApplication::sharedApplication(main).windows();
    if let Some(native) = windows.iter().find(|native| {
        native.contentView().is_some_and(|view| {
            std::ptr::from_ref(&*view).cast_mut().cast() == handle.ns_view.as_ptr()
        })
    }) {
        let mut behavior = native.collectionBehavior();
        behavior.remove(NSWindowCollectionBehavior::FullScreenPrimary);
        behavior.insert(NSWindowCollectionBehavior::FullScreenAuxiliary);
        native.setCollectionBehavior(behavior);
    }
}

impl HostSession {
    pub(super) fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<(), HostError> {
        #[cfg(feature = "backend-cpu")]
        let window = self.open_with_backend(event_loop, attributes, options)?;
        #[cfg(not(feature = "backend-cpu"))]
        let window = {
            let mut window = self.create_native_window(event_loop, attributes, options)?;
            self.open_gpu_window(&mut window)?;
            window
        };
        if !DEFER_WINDOW_REVEAL {
            window.window.set_visible(true);
        }
        self.native.insert(window.window.id(), id);
        self.windows.insert(id, window);
        Ok(())
    }

    fn create_native_window(
        &self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        mut options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        options.transparent = attributes.transparent;
        #[cfg(target_os = "macos")]
        let auxiliary = !attributes.decorations
            && !attributes.resizable
            && attributes.window_level == winit::window::WindowLevel::AlwaysOnTop;
        let window = Arc::new(event_loop.create_window(attributes.with_theme(options.theme))?);
        #[cfg(target_os = "macos")]
        if auxiliary {
            allow_fullscreen_auxiliary(&window);
        }
        if options.theme.is_some() {
            window.set_theme(options.theme);
        }
        let proxy = self.proxy.as_ref().expect("running host").clone();
        let accesskit = Adapter::with_event_loop_proxy(event_loop, &window, proxy);
        Ok(NativeWindow::new(window, accesskit, options))
    }

    fn open_gpu_window(&mut self, window: &mut NativeWindow) -> Result<(), HostError> {
        if let Some(instance) = &self.instance
            && self.lost_gpu().is_none()
        {
            let surface = instance
                .create_surface(Arc::clone(&window.window))
                .map_err(gpu_error)?;
            self.ensure_gpu(Some(&surface))?;
            let size = window.inner_size;
            if let Some(gpu) = &self.gpu
                && let Some(graphics) = WindowGpu::new(surface, gpu, size, window.options)?
            {
                window.install_gpu(graphics, size);
            }
            if self.windows.is_empty() && self.prefers_hardware_gpu() && self.lost_gpu().is_some() {
                return Err(gpu_error("device lost during startup"));
            }
        }
        Ok(())
    }

    #[cfg(feature = "backend-cpu")]
    fn open_with_backend(
        &mut self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        if self.config.backend == HostBackend::Cpu || self.cpu.is_some() {
            return self.open_cpu_window(event_loop, attributes, options);
        }
        let mut window = self.create_native_window(event_loop, attributes.clone(), options)?;
        match self.open_gpu_window(&mut window) {
            Err(error) if self.windows.is_empty() && self.prefers_hardware_gpu() => {
                // Release the GPU's window surface before initializing software presentation.
                drop(window);
                self.gpu = None;
                self.instance = None;
                self.open_cpu_window(event_loop, attributes, options)
                    .map_err(|cpu| HostError::BackendStartup {
                        gpu: error.to_string(),
                        cpu: Box::new(cpu),
                    })
            }
            result => result.map(|()| window),
        }
    }

    #[cfg(feature = "backend-cpu")]
    fn open_cpu_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        let mut window =
            self.create_native_window(event_loop, attributes.with_transparent(false), options)?;
        let cpu = match &mut self.cpu {
            Some(cpu) => cpu,
            slot => slot.insert(SharedCpuContext::new(event_loop.owned_display_handle())?),
        };
        window.cpu = Some(cpu.create_window(Arc::clone(&window.window))?);
        Ok(window)
    }

    records! {
        pub(super) fn retire(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
            self.clear_drag(event_loop, Some(id));
            self.drag.native.forget_window(id);
            let Some(window) = live_window(&mut self.windows, id) else { return; };
            window.show(None, &mut self.surfaces, Instant::now());
            window.pending = None;
            window.retiring = true;
            window.window.set_visible(false);
            window.set_lock(LockOwner::None);
            let proxy = self.proxy.as_ref().expect("running host").clone();
            if let Some(gpu) = self.gpu.as_ref().filter(|gpu| !gpu.errors.is_lost()) {
                gpu.queue.on_submitted_work_done(move || {
                    let _ = proxy.send_event(HostEvent::GpuDrained(id));
                });
            } else {
                let _ = proxy.send_event(HostEvent::GpuDrained(id));
            }
        }

        pub(super) fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
            self.clear_drag(event_loop, None);
            self.exiting = true;
            self.shutdown_deadline = Some(Instant::now() + Duration::from_secs(2));
            for id in self.windows.keys().copied().collect::<Vec<_>>() {
                self.retire(event_loop, id);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/support/native_text.rs"]
mod native_text;

#[cfg(test)]
#[path = "../../tests/support/native_gpu_window.rs"]
mod native_gpu_window;
