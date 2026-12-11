use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fret_base::{BaseRuntime, CONTROL_TAGS};
use fret_core::input::KeyCode;
use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list, extract_draw_list_with_overlay};
use fret_core::semantics::SemanticsRole;
use fret_core::text::{Blob, GenericFamily, TextLayoutCache};
use fret_core::{
    ActiveInputDevice, InputEvent, InputResponse, NavDirection, NodeId, NodeKind, UiAction, UiTree,
};
use fret_data::asset::{
    AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, load_blueprint,
};
use fret_data::atlas::{AtlasPage, ResourceMap};
use fret_data::patch::{MountOptions, MountedBlueprint};
use fret_data::runtime::BundleMaterialBinding;
use fret_data::{DataStore, UiBlueprint, UiValue};
use fret_devtools::{BatchTrace, DevTools, DevToolsAction, FrameTiming, StageTiming, TimingStage};
use fret_host::session::NativeKey;
use fret_render::{DrawList, MaterialId, NineSliceInsets, Rect, TextureId, UiSurface, UvRect};

#[path = "../../src/shell/devtools_skin.rs"]
mod devtools_skin;

use super::{HudAssets, Result, THEMED_HUD};

pub(super) const BLUEPRINT: &str = "hud.fret";
pub(super) const THEME: &str = "hud_theme.fret";
pub(super) const SHADER: &str = "hud_glow.wgsl";
pub(super) const RESOURCE_DIR: &str = "hud_assets/";
pub(super) const ATLAS: &str = "hud_assets/hud_atlas.json";
pub(super) const FONT_FILES: [&str; 2] = ["hud_assets/hud.ttf", "hud_assets/hud.otf"];
const COOLDOWN: Duration = Duration::from_secs(3);
const PANEL_TEXTURE: NonZeroU32 = NonZeroU32::MIN;
const AMBER_THEME: &str = "hud.amber_theme";

#[derive(Clone, Copy)]
pub(super) struct PanelSprite {
    pub texture: NonZeroU32,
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
    panel_sprite: PanelSprite,
    cooldown: Option<NodeId>,
    glow: Option<[f32; 3]>,
    fired_at: Option<Instant>,
    motion_time: Option<Instant>,
    controls: BaseRuntime,
    tools: DevTools,
    batches: Vec<BatchTrace>,
    batches_changed: bool,
}

impl Hud {
    pub fn new(
        blueprint: UiBlueprint,
        text: TextLayoutCache,
        material: MaterialId,
        sprite: PanelSprite,
    ) -> Result<Self> {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        set(&mut store, AMBER_THEME, false.into());
        write_sprite(&mut store, sprite);
        let shader = store.path("hud.cooldown_material");
        let binding = BundleMaterialBinding::new(SHADER, shader, &[])?;
        if material.0 != 0 {
            let generation = store
                .material_registry_mut()
                .register(material, binding.layout().clone())?;
            store.set_registered_material(shader, material, generation)?;
        }
        set(&mut store, "hud.status", UiValue::Str("Ready".into()));
        let mut controls = BaseRuntime::default();
        let module = blueprint.compile(CONTROL_TAGS)?;
        let mut mounted = MountOptions {
            track_changes: true,
            ..Default::default()
        }
        .with_materials(vec![binding])
        .mount(&module, &mut tree, &mut store, "PlayerHud")?;
        controls.attach(&mut tree, &mut store, &mounted)?;
        controls.flush(&mut tree, &mut store, &mut mounted)?;
        let mut hud = Self {
            tree,
            store,
            text,
            paint_cache: PaintCache::new(),
            list: DrawList::with_capacity(64, 256),
            mounted,
            panel_sprite: sprite,
            cooldown: None,
            glow: None,
            fired_at: None,
            motion_time: None,
            controls,
            tools: DevTools::default(),
            batches: Vec::new(),
            batches_changed: false,
        };
        hud.cooldown = hud.node("cooldown");
        hud.project_panel_sprite()?;
        Ok(hud)
    }

    pub fn node(&self, key: &str) -> Option<NodeId> {
        self.tree.find_by_key(self.mounted.root(), key)
    }

    pub fn patch(&mut self, blueprint: UiBlueprint) -> Result<()> {
        self.controls.reload(
            &mut self.tree,
            &mut self.store,
            &mut self.mounted,
            blueprint,
        )?;
        self.cooldown = self.node("cooldown");
        self.project_panel_sprite()
    }

    pub fn set_sprite(&mut self, sprite: PanelSprite) -> Result<()> {
        self.panel_sprite = sprite;
        write_sprite(&mut self.store, sprite);
        self.store.flush(&mut self.tree);
        self.project_panel_sprite()
    }

    fn project_panel_sprite(&mut self) -> Result<()> {
        if let Some(panel) = self.node("panel")
            && matches!(
                self.tree.kind(panel),
                Some(NodeKind::Box | NodeKind::Sprite { .. })
            )
        {
            // The atlas region is supplied by the live image provider.
            let sprite = self.panel_sprite;
            let mut semantics = self
                .tree
                .authored_semantics(panel)
                .cloned()
                .unwrap_or_default();
            let mut node = self.tree.node_mut(panel)?;
            node.set_kind(NodeKind::Sprite {
                texture: TextureId(sprite.texture.get()),
                uv: sprite.uv,
                nine_slice: sprite.nine_slice,
            })?;
            if semantics.role == SemanticsRole::Auto {
                semantics.role = SemanticsRole::Box;
                node.set_semantics(Some(semantics))?;
            }
        }
        Ok(())
    }

    pub fn set_glow(&mut self, glow: Option<[f32; 3]>) {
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
            self.tools.open(
                &mut self.tree,
                &mut self.store,
                root,
                root,
                &devtools_skin::skin()?,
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

    pub fn needs_redraw(&self) -> bool {
        self.fired_at.is_some() || self.tree.has_active_animations() || self.batches_changed
    }

    fn advance_motion_clock(&mut self, now: Instant) {
        let dt = self.motion_time.replace(now).map_or(0.0, |then| {
            now.saturating_duration_since(then).as_secs_f32()
        });
        let _ = self.tree.tick_animations(dt);
    }

    pub fn extract(&mut self, surface: UiSurface, now: Instant) -> Result<()> {
        self.advance_motion_clock(now);
        let _ = self.drain_actions(now)?;
        let progress = if let Some(start) = self.fired_at {
            let progress =
                now.saturating_duration_since(start).as_secs_f32() / COOLDOWN.as_secs_f32();
            if progress >= 1.0 {
                self.fired_at = None;
                set(&mut self.store, "hud.status", UiValue::Str("Ready".into()));
            }
            progress.min(1.0)
        } else {
            1.0
        };
        self.controls
            .flush(&mut self.tree, &mut self.store, &mut self.mounted)?;
        if let Some(node) = self.cooldown
            && matches!(self.tree.kind(node), Some(NodeKind::Custom { .. }))
        {
            if let Some([r, g, b]) = self.glow {
                let bytes = [progress, r, g, b, 1.0].map(f32::to_ne_bytes);
                self.tree.node_mut(node).and_then(|mut node| {
                    node.set_material_parameters(Some(bytes.as_flattened()))
                })?;
            } else {
                self.tree.node_mut(node).and_then(|mut node| {
                    node.set_material_parameters(Some(&progress.to_ne_bytes()))
                })?;
            }
        }
        let layout_start = self.tools.is_open().then(Instant::now);
        self.layout(surface);
        self.batches_changed = false;
        let root = self.mounted.root();
        if let Some(layout_start) = layout_start {
            devtools_skin::sync_appearance(&self.tree, &mut self.store, root);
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
                    app: None,
                },
            );
        } else {
            extract_draw_list(
                &self.tree,
                root,
                &mut self.text,
                &mut self.paint_cache,
                surface.scale_factor(),
                &mut self.list,
            );
        }
        self.tree.clear_dirty();
        if !self.tree.has_active_animations() {
            self.motion_time = None;
        }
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

fn set(store: &mut DataStore, name: &str, value: UiValue) {
    let id = store.path(name);
    let _ = store.set(id, value);
}

fn write_sprite(store: &mut DataStore, sprite: PanelSprite) {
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
        blueprint,
        TextLayoutCache::new(),
        MaterialId(1),
        PanelSprite {
            texture: PANEL_TEXTURE,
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
    assert!(hud.needs_redraw());
    hud.extract(surface, now + Duration::from_millis(60))?;
    assert!((hud.tree.style(panel).unwrap().opacity - 0.5).abs() < 1e-6);
    assert_eq!(
        hud.store.get(status).and_then(UiValue::as_str),
        Some("Scan started")
    );
    assert!(hud.needs_redraw());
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
    hud.extract(surface, end + COOLDOWN)?;
    assert_eq!(
        hud.store.get(status).and_then(UiValue::as_str),
        Some("Ready")
    );
    assert!(!hud.needs_redraw());
    Ok(())
}

pub(super) fn blueprint(assets: &mut impl AssetProvider) -> Result<UiBlueprint> {
    let uri = AssetUri::new(THEMED_HUD)?;
    let blueprint = match load_blueprint(&mut HudAssets(assets), &uri)? {
        LoadOutcome::Ready(blueprint) => blueprint,
        LoadOutcome::Pending { uris, .. } => {
            return Err(format!("pending HUD imports {uris:?}").into());
        }
    };
    validate_blueprint(&blueprint)?;
    Ok(blueprint)
}

pub(super) fn validate_blueprint(blueprint: &UiBlueprint) -> Result<()> {
    for asset in blueprint.extract_manifest()?.assets {
        if asset.name.ends_with(".wgsl") && asset.name != SHADER {
            return Err(format!(
                "HUD material `{}` is unavailable at {:?}",
                asset.name, asset.span
            )
            .into());
        }
    }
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
