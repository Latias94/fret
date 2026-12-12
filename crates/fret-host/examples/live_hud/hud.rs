use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fret_base::BaseRuntime;
use fret_core::input::KeyCode;
use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
use fret_core::paint::{
    PaintCache, PaintOverlay, PaintOverlayContext, extract_draw_list_with_overlay,
};
use fret_core::text::{Blob, GenericFamily, TextLayoutCache};
use fret_core::{
    ActiveInputDevice, InputEvent, InputResponse, NavDirection, NodeId, ThemedBackground, UiAction,
    UiTree, WakeDemand,
};
use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri};
use fret_data::atlas::{AtlasPage, AtlasRect, ResourceMap};
use fret_data::blueprint::SourceSpan;
use fret_data::patch::{MountOptions, MountedBlueprint, ReloadDecision};
use fret_data::{DataStore, UiValue};
use fret_devtools::{BatchTrace, DevTools, DevToolsAction, FrameTiming, StageTiming, TimingStage};
use fret_host::HostSessionDriver;
use fret_host::driver_core::{SurfaceClock, sequential_frame_clock};
use fret_host::session::NativeKey;
use fret_loader::blake3_64;
use fret_render::{
    BgImageRomTemplate, Color, DrawList, MaterialId, NineSliceInsets, PaintInkRef, PaintTemplateId,
    Rect, UiSurface, UvRect,
};

#[path = "../../src/shell/devtools_skin.rs"]
mod devtools_skin;

use super::{
    Result,
    sources::{ATLAS_IMAGE, HudBlueprint},
};

pub(super) const BLUEPRINT: &str = "hud.fret";
pub(super) const THEME: &str = "hud_theme.fret";
pub(super) const SHADER: &str = "hud_glow.wgsl";
pub(super) const RESOURCE_DIR: &str = "hud_assets/";
pub(super) const ATLAS: &str = "hud_assets/hud_atlas.json";
pub(super) const FONT_FILES: [&str; 2] = ["hud_assets/hud.ttf", "hud_assets/hud.otf"];
const COOLDOWN: Duration = Duration::from_secs(3);
const COOLDOWN_SAMPLE_INTERVAL: Duration = Duration::from_millis(32);
// Host-projected paint lives above the verified bundle's bounded ROM indices.
const PANEL_IMAGE: PaintTemplateId = PaintTemplateId(u32::MAX);
const PANEL_TINT: PaintInkRef = PaintInkRef(0x3fff_ffff);
const PANEL_TEXTURE: NonZeroU32 = NonZeroU32::MIN;
const AMBER_THEME: &str = "hud.amber_theme";

#[derive(Clone, Copy)]
pub(super) struct PanelSprite {
    pub texture: NonZeroU32,
    pub frame: AtlasRect,
    uv: UvRect,
    nine_slice: Option<NineSliceInsets>,
}

#[derive(Clone, Copy)]
pub(super) enum Pad {
    Move(NavDirection),
    Confirm,
}

pub(super) struct Hud {
    pub tree: UiTree,
    pub store: DataStore,
    pub text: TextLayoutCache,
    paint_cache: PaintCache,
    pub list: DrawList,
    mounted: MountedBlueprint,
    panel: Option<NodeId>,
    panel_texture: NonZeroU32,
    cooldown: Option<NodeId>,
    material: MaterialId,
    glow: Option<[f32; 3]>,
    fired_at: Option<Instant>,
    clock: Option<SurfaceClock>,
    last_sample: Option<Instant>,
    controls: BaseRuntime,
    tools: DevTools,
    tools_appearance: devtools_skin::Appearance,
    batches: Vec<BatchTrace>,
    batches_changed: bool,
}

impl Hud {
    pub fn new(
        blueprint: HudBlueprint,
        text: TextLayoutCache,
        material: MaterialId,
        sprite: PanelSprite,
    ) -> Result<Self> {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        set(&mut store, AMBER_THEME, false.into());
        write_sprite(&mut store, sprite);
        set(&mut store, "hud.status", UiValue::Str("Ready".into()));
        let mut controls = BaseRuntime::default();
        // HUD controls are native nodes. The host supplies the cooldown paint at extraction.
        let module = blueprint.source.compile(&[])?;
        let options = MountOptions {
            track_changes: true,
            ..Default::default()
        };
        let mut mounted = module.mount(&mut tree, &mut store, "PlayerHud", options)?;
        controls.attach(&mut tree, &mut store, &mounted)?;
        controls.flush(&mut tree, &mut store, &mut mounted)?;
        let mut hud = Self {
            tree,
            store,
            text,
            paint_cache: PaintCache::new(),
            list: DrawList::with_capacity(64, 256),
            mounted,
            panel: None,
            panel_texture: sprite.texture,
            cooldown: None,
            material,
            glow: None,
            fired_at: None,
            clock: None,
            last_sample: None,
            controls,
            tools: DevTools::default(),
            tools_appearance: devtools_skin::Appearance::default(),
            batches: Vec::new(),
            batches_changed: false,
        };
        hud.resolve_paint_nodes(blueprint.cooldown_material);
        Ok(hud)
    }

    pub fn node(&self, key: &str) -> Option<NodeId> {
        self.tree.find_by_key(self.mounted.root(), key)
    }

    pub fn patch(&mut self, blueprint: HudBlueprint) -> Result<()> {
        self.controls.reload(
            &mut self.tree,
            &mut self.store,
            &mut self.mounted,
            blueprint.source,
        )?;
        self.resolve_paint_nodes(blueprint.cooldown_material);
        Ok(())
    }

    pub(super) fn preserved_event_route(&self, node: NodeId) -> bool {
        self.mounted.reload_impact().is_some_and(|impact| {
            impact.survivors.iter().any(|survivor| {
                survivor.previous == node
                    && survivor.current == Some(node)
                    && survivor.resources.event_route == ReloadDecision::Preserve
            })
        })
    }

    fn resolve_paint_nodes(&mut self, material: Option<SourceSpan>) {
        self.panel = self.node("panel");
        self.cooldown = material.and_then(|site| {
            let node = self.node("cooldown")?;
            let span = self.mounted.source_span(node)?;
            (span.file_id == site.file_id
                && span.start >= site.start
                && span.start < site.start + site.len)
                .then_some(node)
        });
    }

    pub fn set_sprite(&mut self, sprite: PanelSprite) {
        write_sprite(&mut self.store, sprite);
        self.panel_texture = sprite.texture;
    }

    fn update_panel_background(&mut self) {
        let Some(panel) = self.panel else {
            return;
        };
        // The bundle evaluates the authored image record. The host resolves its
        // atlas-backed image to the texture registered by the renderer.
        let image = self.mounted.active_prop(&self.store, panel, "bg_image");
        let paint = image
            .as_ref()
            .and_then(UiValue::as_object)
            .and_then(|image| (image.get("src")?.as_u64()? == ATLAS_IMAGE).then_some(image));
        if let Some(image) = paint {
            let slice = image.get("slice").and_then(UiValue::as_object);
            let insets = ["top", "bottom", "start", "end"].map(|name| {
                match slice.and_then(|record| record.get(name)) {
                    Some(UiValue::Length(Length::Px(value))) => *value,
                    _ => 0.0,
                }
            });
            let mode = |name, names: &[&str]| {
                let variant = image.get(name).and_then(UiValue::as_u64);
                names
                    .iter()
                    .position(|name| variant == Some(blake3_64(name.as_bytes())))
                    .unwrap_or(0) as u8
            };
            let tint = match image.get("tint") {
                Some(UiValue::Color(color)) => *color,
                _ => Color::WHITE,
            };
            self.tree.set_themed_paint_ink(None, PANEL_TINT, tint);
            self.tree.set_bg_image_template(
                PANEL_IMAGE,
                BgImageRomTemplate {
                    asset_id: self.panel_texture.get(),
                    tint: PANEL_TINT,
                    fit: mode("fit", &["fill", "contain", "cover", "scale_down"]),
                    repeat: mode("repeat", &["none", "x", "y", "both"]),
                    sampling: mode("sampling", &["linear", "nearest"]),
                    flags: 0,
                    slice_insets: insets,
                },
            );
        }
        self.tree.set_node_themed_background(
            panel,
            ThemedBackground {
                image: paint.map(|_| PANEL_IMAGE),
                gradient: None,
            },
        );
    }

    pub fn set_material(&mut self, material: MaterialId, glow: Option<[f32; 3]>) {
        self.material = material;
        self.glow = glow;
    }

    pub fn set_fonts(&mut self, fonts: TextLayoutCache) {
        self.text = fonts;
        self.tree.invalidate_text_measurements();
    }

    pub fn input(
        &mut self,
        input: Pad,
        device: ActiveInputDevice,
        now: Instant,
    ) -> Result<Option<UiAction>> {
        let event = match input {
            Pad::Move(direction) => InputEvent::Navigate {
                seat: fret_core::SeatId::PRIMARY,
                direction,
                device,
            },
            Pad::Confirm => InputEvent::Confirm {
                seat: fret_core::SeatId::PRIMARY,
                device,
            },
        };
        self.dispatch(event, now).map(|(_, action)| action)
    }

    pub fn key(&mut self, key: NativeKey<'_>, now: Instant) -> Result<InputResponse> {
        let mut result = Ok(InputResponse::default());
        key.dispatch(|event| {
            result = self.dispatch(event, now).map(|(response, _)| response);
            result.as_ref().copied().unwrap_or_default()
        });
        result
    }

    pub fn dispatch(
        &mut self,
        event: InputEvent,
        now: Instant,
    ) -> Result<(InputResponse, Option<UiAction>)> {
        self.advance_motion_clock(now);
        let consumed = InputResponse {
            consumed: true,
            ..Default::default()
        };
        if let InputEvent::KeyDown { stroke, repeat } = &event
            && !stroke.modifiers.ctrl
            && !stroke.modifiers.meta
        {
            match stroke.key {
                KeyCode::Function(12) => {
                    if !repeat {
                        self.toggle_inspector()?;
                    }
                    return Ok((consumed, None));
                }
                KeyCode::Function(2) => {
                    if !repeat {
                        self.toggle_theme()?;
                    }
                    return Ok((consumed, None));
                }
                _ => {}
            }
        }
        let root = self.mounted.root();
        if self.tools.pick_input(
            &mut self.tree,
            &mut self.store,
            &mut [&mut self.mounted],
            root,
            &event,
        )? {
            return Ok((consumed, None));
        }
        let origin = self.tree.surface_origin(root);
        let response = self.controls.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event.clone(),
            Default::default(),
        );
        if let Some(tap) = self.tools.event_tap() {
            tap.record_input(origin, &event, &response);
        }
        let forwarded = self.drain_actions(now)?;
        self.controls
            .flush(&mut self.tree, &mut self.store, &mut self.mounted)?;
        Ok((response, forwarded))
    }

    fn drain_actions(&mut self, now: Instant) -> Result<Option<UiAction>> {
        let mut forwarded = None;
        while self.store.has_pending_publication(&self.tree) {
            let batch = self
                .store
                .publish_frame(&mut self.tree, [&mut self.mounted])?;
            for request in batch.confirmations {
                self.store.resolve_confirmation(&self.tree, request, false);
            }
            for action in batch.actions.into_iter().map(|item| item.action) {
                if let Some(tap) = self.tools.event_tap() {
                    tap.record_action(&self.store, &action);
                    match self.tools.handle_action(
                        &mut self.tree,
                        &mut self.store,
                        &mut [&mut self.mounted],
                        &action,
                    )? {
                        DevToolsAction::Closed => {
                            self.batches.clear();
                            continue;
                        }
                        DevToolsAction::Handled => continue,
                        _ => {}
                    }
                }
                if let UiAction::Trigger { action, .. } = &action
                    && let Some(status) = match self.store.action_interner().resolve(*action) {
                        Some("hud.shield") => Some("Shield deployed"),
                        Some("hud.pulse") => Some("Pulse emitted"),
                        Some("hud.repair") => Some("Repair engaged"),
                        Some("hud.scan") => Some("Scan started"),
                        _ => None,
                    }
                {
                    set(&mut self.store, "hud.status", UiValue::Str(status.into()));
                    self.fired_at = Some(now);
                }
                forwarded.get_or_insert(action);
            }
        }
        Ok(forwarded)
    }

    fn toggle_theme(&mut self) -> Result<()> {
        let path = self.store.path(AMBER_THEME);
        let enabled = self.store.get(path).and_then(UiValue::as_bool) == Some(true);
        let _ = self.store.set(path, (!enabled).into());
        self.controls
            .flush(&mut self.tree, &mut self.store, &mut self.mounted)?;
        Ok(())
    }

    fn toggle_inspector(&mut self) -> Result<()> {
        if self.tools.is_open() {
            self.tools
                .close(&mut self.tree, &mut self.store, &mut [&mut self.mounted])?;
            self.batches.clear();
        } else {
            let root = self.mounted.root();
            self.tools_appearance.open(
                &mut self.tools,
                &mut self.tree,
                &mut self.store,
                root,
                root,
            )?;
        }
        Ok(())
    }

    pub fn inspector(&self) -> Option<&DevTools> {
        self.tools.is_open().then_some(&self.tools)
    }

    pub fn set_batch_trace(&mut self, trace: impl Iterator<Item = fret_wgpu::BatchBreak>) {
        let batches: Vec<_> = trace
            .take(512)
            .map(|batch| BatchTrace {
                rect: batch.bounds,
                instance_start: batch.instance_start,
                reason: batch.reason,
            })
            .collect();
        self.batches_changed = batches != self.batches;
        if self.batches_changed {
            self.tools.record_batches(batches.iter().copied());
            self.batches = batches;
        }
    }

    pub fn wake_demand(&self) -> WakeDemand {
        if self.batches_changed || self.store.has_pending_publication(&self.tree) {
            return WakeDemand::ContinuousFrame;
        }
        // Relative producers such as the caret measure from the last tick.
        let monotonic_ns = self.tree.frame_monotonic_ns();
        let demand = HostSessionDriver::wake_demand(
            &self.tree,
            &self.store,
            &self.controls,
            self.mounted.root(),
            monotonic_ns,
        )
        .demand;
        if let (Some(start), Some(clock)) = (self.fired_at, &self.clock) {
            let end = start + COOLDOWN;
            // The visible ring samples progress at a bounded cadence. A cooldown
            // without painted progress needs only its completion frame.
            let due = if self.material.0 != 0
                && self.cooldown.is_some_and(|node| self.tree.is_painted(node))
            {
                (self.last_sample.unwrap_or(start) + COOLDOWN_SAMPLE_INTERVAL).min(end)
            } else {
                end
            };
            demand.combine(WakeDemand::OneShotDeadline {
                deadline_ns: clock.nanoseconds(due),
            })
        } else {
            demand
        }
    }

    pub fn wake_instant(&self, deadline_ns: u64) -> Option<Instant> {
        self.clock
            .as_ref()?
            .instant_at(Duration::from_nanos(deadline_ns))
    }

    fn advance_motion_clock(&mut self, now: Instant) {
        let clock = self.clock.get_or_insert_with(|| SurfaceClock::new(now));
        let sample = clock.frame(
            sequential_frame_clock(&mut self.last_sample, now),
            self.controls.frame_counter().saturating_add(1),
        );
        self.tree.catch_up_frame_clock(sample);
        let _ = self
            .tree
            .tick_animations_domains_for_frame(sample.frame_epoch, 0.0, 0.0);
        self.controls
            .advance_for_frame(&mut self.tree, &mut self.store, sample);
        let _ = self.tree.resolve_keymap_deadlines();
    }

    pub fn extract(&mut self, surface: UiSurface, now: Instant) -> Result<()> {
        self.tree.admit_anim_frame_requests(self.mounted.root());
        self.advance_motion_clock(now);
        let _ = self.drain_actions(now)?;
        let progress = if let Some(start) = self.fired_at {
            let elapsed = now.saturating_duration_since(start);
            if elapsed >= COOLDOWN {
                self.fired_at = None;
                set(&mut self.store, "hud.status", UiValue::Str("Ready".into()));
                1.0
            } else {
                elapsed.as_secs_f32() / COOLDOWN.as_secs_f32()
            }
        } else {
            1.0
        };
        self.controls
            .flush(&mut self.tree, &mut self.store, &mut self.mounted)?;
        self.update_panel_background();
        let mut cooldown = CooldownPaint {
            node: self.cooldown,
            material: self.material,
            progress,
            glow: self.glow,
        };
        let layout_start = self.tools.is_open().then(Instant::now);
        self.layout(surface);
        self.batches_changed = false;
        let root = self.mounted.root();
        if let Some(layout_start) = layout_start {
            self.tools_appearance.refresh(
                &mut self.tools,
                &mut self.tree,
                &mut self.store,
                root,
                &mut [&mut self.mounted],
            )?;
            if let Some(tap) = self.tools.perf_tap() {
                let frame = tap
                    .frames()
                    .next_back()
                    .map_or(0, |sample| sample.frame + 1);
                tap.record(FrameTiming {
                    frame,
                    stages: [(
                        TimingStage::Layout,
                        StageTiming {
                            cpu: Some(layout_start.elapsed()),
                            gpu: None,
                        },
                    )]
                    .into(),
                });
            }
            self.tools
                .sync(&mut self.tree, &mut self.store, &mut [&mut self.mounted])?;
            if !self.tools.wants_batch_trace() {
                self.batches.clear();
            }
            self.layout(surface);
            let marks = self.tools.overlay_descriptors(&self.tree, &self.store);
            extract_draw_list_with_overlay(
                &self.tree,
                root,
                &mut self.text,
                &mut self.paint_cache,
                surface.scale_factor(),
                &mut self.list,
                &mut devtools_skin::DiagnosticOverlay {
                    root,
                    marks: &marks,
                    app: Some(&mut cooldown),
                },
            );
        } else {
            extract_draw_list_with_overlay(
                &self.tree,
                root,
                &mut self.text,
                &mut self.paint_cache,
                surface.scale_factor(),
                &mut self.list,
                &mut cooldown,
            );
        }
        self.tree.clear_dirty();
        Ok(())
    }

    pub fn ime_query(&mut self) -> Option<fret_core::ImeQuery> {
        self.tree.ime_query(self.mounted.root(), &mut self.text)
    }

    pub fn mounted_value(&self, node: NodeId, name: &str) -> Option<&UiValue> {
        self.mounted
            .get_local(&self.store, self.mounted.instance(node)?, name)
    }

    fn layout(&mut self, surface: UiSurface) {
        let metrics = ViewportMetrics::new(surface.logical_size().into());
        let scale = surface.scale_factor();
        self.tree.layout(
            LayoutPass::new(metrics)
                .for_surface(surface)
                .with_text(&mut self.text, scale),
        );
    }
}

struct CooldownPaint {
    node: Option<NodeId>,
    material: MaterialId,
    progress: f32,
    glow: Option<[f32; 3]>,
}

impl PaintOverlay for CooldownPaint {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (self.node == Some(node) && self.material.0 != 0).then_some(bounds)
    }

    fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        let bytes = if let Some([r, g, b]) = self.glow {
            [self.progress, r, g, b, 1.0]
        } else {
            [self.progress, 0.0, 0.0, 0.0, 0.0]
        }
        .map(f32::to_ne_bytes);
        let len = if self.glow.is_some() { 20 } else { 4 };
        out.push_material(
            context.bounds,
            self.material,
            &bytes.as_flattened()[..len],
            context.opacity,
            4,
        );
    }
}

fn set(store: &mut DataStore, name: &str, value: UiValue) {
    let id = store.path(name);
    let _ = store.set(id, value);
}

fn write_sprite(store: &mut DataStore, sprite: PanelSprite) {
    set(store, "hud.atlas", ATLAS_IMAGE.into());
    let uv = sprite.uv;
    let insets = sprite.nine_slice.unwrap_or_default();
    set(
        store,
        "hud.panel_uv",
        UiValue::List([uv.u0, uv.v0, uv.u1, uv.v1].map(UiValue::from).into()),
    );
    set(
        store,
        "hud.panel_insets",
        UiValue::List(
            insets
                .to_array()
                .map(|px| UiValue::Length(Length::Px(px)))
                .into(),
        ),
    );
}

#[cfg(test)]
#[test]
fn panel_insets_keep_left_right_top_bottom_order() {
    let mut store = DataStore::new();
    write_sprite(
        &mut store,
        PanelSprite {
            texture: PANEL_TEXTURE,
            frame: AtlasRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            uv: UvRect::FULL,
            nine_slice: Some(NineSliceInsets {
                left: 1.0,
                right: 2.0,
                top: 3.0,
                bottom: 4.0,
                inset_scale: 1.0,
            }),
        },
    );
    let path = store.find_path("hud.panel_insets").unwrap();
    assert_eq!(
        store.get(path).and_then(UiValue::as_list),
        Some(
            [1.0, 2.0, 3.0, 4.0]
                .map(|px| UiValue::Length(Length::Px(px)))
                .as_slice()
        )
    );
}

#[cfg(test)]
#[test]
fn authored_hud_motion_advances_and_returns_to_idle() -> Result<()> {
    let blueprint = fret_data::parse_blueprint(
        r#"
        @fret(1)

        action hud_repair() = "hud.repair"
        action hud_scan() = "hud.scan"

        keyframes appear {
            from {
                opacity: 0
            }
            50% {
                emit hud_scan()
            }
            to {
                opacity: 1
            }
        }

        export component PlayerHud() {
            state finished: Bool = false

            frame &panel(key: "panel", w: 80dp, h: 40dp)
                @animation(track: "appear", frames: appear, duration: 120ms, curve: .linear) {
                on animation_end => {
                    set finished = true
                    emit hud_repair()
                }
            }
        }
        "#,
    )?;
    let mut hud = Hud::new(
        HudBlueprint {
            source: blueprint,
            cooldown_material: None,
        },
        TextLayoutCache::new(),
        MaterialId(1),
        PanelSprite {
            texture: PANEL_TEXTURE,
            frame: AtlasRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            uv: UvRect::FULL,
            nine_slice: None,
        },
    )?;
    let panel = hud.node("panel").ok_or("missing HUD panel")?;
    let surface = UiSurface::Offscreen {
        width: 160.0,
        height: 90.0,
        scale_factor: 1.0,
    };
    let now = Instant::now();
    hud.extract(surface, now)?;
    let status = hud.store.find_path("hud.status").unwrap();
    assert_eq!(hud.tree.style(panel).unwrap().opacity, 0.0);
    assert_eq!(hud.mounted_value(panel, "finished"), Some(&false.into()));
    assert_eq!(hud.wake_demand(), WakeDemand::ContinuousFrame);
    hud.extract(surface, now + Duration::from_millis(60))?;
    assert!((hud.tree.style(panel).unwrap().opacity - 0.5).abs() < 1e-6);
    assert_eq!(
        hud.store.get(status).and_then(UiValue::as_str),
        Some("Scan started")
    );
    assert_eq!(hud.wake_demand(), WakeDemand::ContinuousFrame);
    let end = now + Duration::from_millis(120);
    hud.extract(surface, end)?;
    assert_eq!(hud.tree.style(panel).unwrap().opacity, 1.0);
    assert_eq!(hud.mounted_value(panel, "finished"), Some(&true.into()));
    assert_eq!(
        hud.store.get(status).and_then(UiValue::as_str),
        Some("Repair engaged")
    );
    assert!(!hud.tree.has_active_animations());
    assert!(!hud.tree.has_input_output());
    let due = end + COOLDOWN;
    let deadline_ns = (Duration::from_millis(120) + COOLDOWN).as_nanos() as u64;
    let wake = WakeDemand::OneShotDeadline { deadline_ns };
    assert_eq!(hud.wake_demand(), wake);
    assert_eq!(hud.wake_instant(deadline_ns), Some(due));
    assert!(!HostSessionDriver::should_present(wake, deadline_ns - 1));
    assert!(HostSessionDriver::should_present(wake, deadline_ns));
    hud.cooldown = Some(panel);
    assert_eq!(
        hud.wake_demand()
            .deadline_ns()
            .and_then(|ns| hud.wake_instant(ns)),
        Some(end + COOLDOWN_SAMPLE_INTERVAL),
    );
    hud.batches_changed = true;
    assert_eq!(hud.wake_demand(), WakeDemand::ContinuousFrame);
    hud.extract(surface, due)?;
    assert_eq!(
        hud.store.get(status).and_then(UiValue::as_str),
        Some("Ready")
    );
    assert_eq!(hud.wake_demand(), WakeDemand::Parked);
    Ok(())
}

pub(super) fn atlas(assets: &mut impl AssetProvider) -> Result<(PanelSprite, AtlasPage)> {
    const PANEL: &str = "panel_frame";
    let bytes = read_asset(assets, ATLAS)?;
    let map = ResourceMap::from_tex_packer(&AssetUri::new(ATLAS)?, bytes.as_ref())?;
    let [page] = map.pages() else {
        return Err("the HUD atlas expects one page".into());
    };
    let missing_panel = || format!("{ATLAS} has no `{PANEL}` sprite");
    let sprite = map.sprite(PANEL).ok_or_else(missing_panel)?;
    if sprite.rotated || sprite.is_trimmed() {
        return Err("the HUD panel expects an unrotated, untrimmed sprite".into());
    }
    let placement = map
        .placement(PANEL, Rect::new(0.0, 0.0, 1.0, 1.0))
        .ok_or_else(missing_panel)?;
    let panel = PanelSprite {
        texture: PANEL_TEXTURE,
        frame: sprite.frame,
        uv: placement.uv,
        nine_slice: placement.nine_slice,
    };
    Ok((panel, page.clone()))
}

pub(super) fn fonts(assets: &mut impl AssetProvider) -> Result<TextLayoutCache> {
    let mut text = TextLayoutCache::new();
    let fonts = text.font_collection_mut();
    let mut families = Vec::new();
    for uri in FONT_FILES {
        let bytes = match assets.fetch(uri) {
            AssetStatus::NotFound => continue,
            status => ready(uri, status)?,
        };
        let registered = fonts.register_fonts(Blob::new(Arc::new(bytes)), None);
        if registered.is_empty() {
            return Err(format!("{uri} has no readable font faces").into());
        }
        families.extend(registered.into_iter().map(|(id, _)| id));
    }
    let fallback = fonts.register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None);
    families.extend(fallback.into_iter().map(|(id, _)| id));
    fonts.set_generic_families(GenericFamily::SansSerif, families.into_iter());
    Ok(text)
}

pub(super) fn read_asset(assets: &mut impl AssetProvider, uri: &str) -> Result<AssetBytes> {
    ready(uri, assets.fetch(uri))
}

fn ready(uri: &str, status: AssetStatus) -> Result<AssetBytes> {
    match status {
        AssetStatus::Ready { bytes, .. } => Ok(bytes),
        AssetStatus::NotFound => Err(format!("{uri} is missing").into()),
        AssetStatus::Pending => Err(format!("{uri} is pending").into()),
        AssetStatus::Error(error) => Err(format!("{uri}: {error}").into()),
    }
}
