use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fret_core::input::KeyCode;
use fret_core::layout::{AvailableSpace, Size, ViewportMetrics, layout_tree};
use fret_core::observe::{CoreFrameStats, UiObserver};
use fret_core::paint::extract_draw_list;
use fret_core::text::{Blob, GenericFamily, TextLayoutCache};
use fret_core::{
    ActiveInputDevice, DirtyFlags, InputEvent, InputResponse, NavDirection, NodeId, NodeKind,
    UiAction, UiTree,
};
use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, load_blueprint};
use fret_data::atlas::{AtlasPage, AtlasSprite, ResourceMap};
use fret_data::patch::{MountedBlueprint, mount_blueprint, patch_blueprint};
use fret_data::{DataStore, UiBlueprint, UiValue};
use fret_host::hot_reload::FsAssetProvider;
use fret_host::session::NativeKey;
use fret_render::{DrawList, MaterialId, TextureId, UiSurface};
use fret_widgets::inspector::{VisualAction, VisualInspector};

use super::Result;

pub(super) const BLUEPRINT: &str = "hud.fret";
pub(super) const THEME: &str = "hud_theme.fret";
pub(super) const SHADER: &str = "hud_glow.wgsl";
pub(super) const RESOURCE_DIR: &str = "hud_assets/";
pub(super) const ATLAS: &str = "hud_assets/hud_atlas.json";
pub(super) const FONT_FILES: [&str; 2] = ["hud_assets/hud.ttf", "hud_assets/hud.otf"];
const COOLDOWN: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
pub(super) enum Pad {
    Move(NavDirection),
    Confirm,
}

#[derive(Clone, Default)]
struct FrameObservation(Arc<Mutex<CoreFrameStats>>);

impl UiObserver for FrameObservation {
    fn on_frame(&mut self, stats: CoreFrameStats) {
        *self.0.lock().expect("HUD frame statistics") = stats;
    }
}

struct Inspector {
    panel: VisualInspector,
    observation: FrameObservation,
    stats_pending: bool,
}

pub(super) struct Hud {
    pub tree: UiTree,
    pub store: DataStore,
    pub text: TextLayoutCache,
    pub list: DrawList,
    mounted: MountedBlueprint,
    cooldown: Option<NodeId>,
    glow: Option<[f32; 3]>,
    fired_at: Option<Instant>,
    amber_theme: bool,
    visual: Option<Inspector>,
}

impl Hud {
    pub fn new(
        blueprint: UiBlueprint,
        text: TextLayoutCache,
        material: MaterialId,
        sprite: AtlasSprite,
    ) -> Result<Self> {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        write_sprite(&mut store, sprite);
        set(&mut store, SHADER, UiValue::I64(i64::from(material.0)));
        set(&mut store, "hud.status", UiValue::Str("Ready".into()));
        let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "PlayerHud", None)?;
        let mut hud = Self {
            tree,
            store,
            text,
            list: DrawList::with_capacity(64, 256),
            mounted,
            cooldown: None,
            glow: None,
            fired_at: None,
            amber_theme: false,
            visual: None,
        };
        hud.cooldown = hud.node("cooldown");
        Ok(hud)
    }

    pub fn node(&self, key: &str) -> Option<NodeId> {
        let mut pending = vec![self.mounted.root()];
        while let Some(id) = pending.pop() {
            if self.tree.key(id) == Some(key) {
                return Some(id);
            }
            pending.extend_from_slice(self.tree.children(id));
        }
        None
    }

    pub fn patch(&mut self, blueprint: UiBlueprint) -> Result<()> {
        patch_blueprint(
            &mut self.tree,
            &mut self.store,
            &mut self.mounted,
            blueprint,
        )?;
        self.cooldown = self.node("cooldown");
        Ok(())
    }

    pub fn set_sprite(&mut self, sprite: AtlasSprite) {
        write_sprite(&mut self.store, sprite);
        self.store.flush(&mut self.tree);
    }

    pub fn set_glow(&mut self, glow: Option<[f32; 3]>) {
        self.glow = glow;
    }

    pub fn set_fonts(&mut self, fonts: TextLayoutCache) {
        self.text = fonts;
        let mut nodes = vec![self.mounted.root()];
        nodes.extend(self.inspector().map(VisualInspector::root));
        while let Some(id) = nodes.pop() {
            if matches!(self.tree.kind(id), Some(NodeKind::Text(_))) {
                self.tree
                    .mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT);
            }
            nodes.extend_from_slice(self.tree.children(id));
        }
    }

    pub fn input(
        &mut self,
        input: Pad,
        device: ActiveInputDevice,
        now: Instant,
    ) -> Result<Option<UiAction>> {
        let event = match input {
            Pad::Move(direction) => InputEvent::Navigate { direction, device },
            Pad::Confirm => InputEvent::Confirm { device },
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
                        self.set_amber_theme(!self.amber_theme)?;
                    }
                    return Ok((consumed, None));
                }
                _ => {}
            }
        }
        let root = self.mounted.root();
        if let Some(visual) = &mut self.visual
            && visual.panel.pick_input(
                &mut self.tree,
                &mut self.store,
                &mut self.mounted,
                root,
                &event,
            )
        {
            return Ok((consumed, None));
        }
        let response = self.tree.dispatch_input(root, event);
        let mut forwarded = None;
        while !self.tree.pending_actions().is_empty() {
            for action in self.tree.drain_actions().collect::<Vec<_>>() {
                if let Some(visual) = &mut self.visual {
                    match visual.panel.handle_action(
                        &mut self.tree,
                        &mut self.store,
                        &mut self.mounted,
                        &action,
                    ) {
                        VisualAction::Handled => {
                            if let UiAction::Trigger { action, .. } = &action
                                && self.store.action_interner().resolve(*action)
                                    == Some("fret.visual.export")
                            {
                                print!("{}", visual.panel.export_diff());
                            }
                            continue;
                        }
                        VisualAction::Close => {
                            self.close_inspector();
                            continue;
                        }
                        VisualAction::Forward => {}
                    }
                }
                if let Some(action) = self.store.route_action(action) {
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
        }
        self.mounted.flush(&mut self.tree, &mut self.store)?;
        Ok((response, forwarded))
    }

    fn set_amber_theme(&mut self, enabled: bool) -> Result<()> {
        let names = enabled.then(|| "amber".into());
        self.mounted
            .set_themes(&mut self.tree, &mut self.store, names)?;
        self.amber_theme = enabled;
        Ok(())
    }

    fn toggle_inspector(&mut self) -> Result<()> {
        if self.visual.is_some() {
            self.close_inspector();
        } else {
            let panel = VisualInspector::mount(&mut self.tree, &mut self.store)?;
            let observation = FrameObservation::default();
            self.tree.set_observer(Some(Box::new(observation.clone())));
            self.visual = Some(Inspector {
                panel,
                observation,
                stats_pending: false,
            });
        }
        Ok(())
    }

    fn close_inspector(&mut self) {
        if let Some(visual) = self.visual.take() {
            self.tree.set_observer(None);
            visual.panel.close(
                &mut self.tree,
                &mut self.store,
                &mut self.mounted,
                &mut self.text,
            );
        }
    }

    pub fn inspector(&self) -> Option<&VisualInspector> {
        self.visual.as_ref().map(|visual| &visual.panel)
    }

    pub fn report_frame(&mut self, batch_breaks: [u32; 6]) {
        // Publish one sample, then redraw its text without feeding that frame back.
        if let Some(visual) = &mut self.visual
            && !std::mem::take(&mut visual.stats_pending)
        {
            let core = *visual.observation.0.lock().expect("HUD frame statistics");
            visual.panel.set_stats(&mut self.store, core, batch_breaks);
            visual.stats_pending = true;
        }
    }

    pub fn needs_redraw(&self) -> bool {
        self.fired_at.is_some()
            || self
                .visual
                .as_ref()
                .is_some_and(|visual| visual.stats_pending)
    }

    pub fn extract(&mut self, surface: UiSurface, now: Instant) -> Result<()> {
        let progress = if let Some(start) = self.fired_at {
            let progress =
                now.saturating_duration_since(start).as_secs_f32() / COOLDOWN.as_secs_f32();
            if progress >= 1.0 {
                self.fired_at = None;
                set(&mut self.store, "hud.status", UiValue::Str("Ready".into()));
                self.mounted.flush(&mut self.tree, &mut self.store)?;
            }
            progress.min(1.0)
        } else {
            1.0
        };
        if let Some(node) = self.cooldown
            && matches!(self.tree.kind(node), Some(NodeKind::Custom { .. }))
        {
            if let Some([r, g, b]) = self.glow {
                let bytes = [progress, r, g, b, 1.0].map(f32::to_ne_bytes);
                self.tree
                    .set_material_parameters(node, bytes.as_flattened())?;
            } else {
                self.tree
                    .set_material_parameters(node, &progress.to_ne_bytes())?;
            }
        }
        if let Some(visual) = &mut self.visual {
            visual.panel.flush(&mut self.tree, &mut self.store)?;
        }
        self.layout(surface);
        if let Some(visual) = &mut self.visual
            && visual.panel.sync_outline(&mut self.tree)
        {
            self.layout(surface);
        }
        extract_draw_list(
            &self.tree,
            self.mounted.root(),
            &mut self.text,
            surface.scale_factor(),
            &mut self.list,
        );
        self.tree.clear_dirty();
        Ok(())
    }

    fn layout(&mut self, surface: UiSurface) {
        let metrics = ViewportMetrics::new(surface.logical_size());
        let scale = surface.scale_factor();
        layout_tree(
            &mut self.tree,
            metrics,
            |id, kind, style, known, available| {
                let Some(content) = kind.text_content() else {
                    return Size::ZERO;
                };
                let available = known
                    .width
                    .map_or(available.width, AvailableSpace::Definite);
                let (width, height) = self
                    .text
                    .measure_intrinsic(id, content, style, available, scale);
                Size { width, height }
            },
        );
    }
}

fn set(store: &mut DataStore, name: &str, value: UiValue) {
    let id = store.path(name);
    store.set(id, value);
}

fn write_sprite(store: &mut DataStore, sprite: AtlasSprite) {
    let uv = sprite.uv;
    let insets = sprite.nine_slice.unwrap_or_default();
    set(store, "hud.atlas", UiValue::Texture(sprite.texture));
    set(
        store,
        "hud.panel_uv",
        UiValue::Vec4([uv.u0, uv.v0, uv.u1, uv.v1]),
    );
    set(
        store,
        "hud.panel_insets",
        UiValue::Vec4([insets.left, insets.top, insets.right, insets.bottom]),
    );
}

pub(super) fn blueprint(assets: &mut FsAssetProvider) -> Result<UiBlueprint> {
    let uri = AssetUri::new(BLUEPRINT)?;
    let Some(blueprint) = load_blueprint(assets, &uri)? else {
        return Err(format!("{uri} is pending").into());
    };
    for asset in blueprint.extract_manifest()?.assets {
        if asset.name.ends_with(".wgsl") && asset.name != SHADER {
            return Err(format!(
                "HUD material `{}` is unavailable at {:?}",
                asset.name, asset.span
            )
            .into());
        }
    }
    Ok(blueprint)
}

pub(super) fn atlas(assets: &mut FsAssetProvider) -> Result<(AtlasSprite, AtlasPage)> {
    let bytes = read_asset(assets, ATLAS)?;
    let map = ResourceMap::from_tex_packer(&AssetUri::new(ATLAS)?, bytes.as_ref(), TextureId(1))?;
    let Some(sprite) = map.sprite("panel_frame") else {
        return Err(format!("{ATLAS} has no `panel_frame` sprite").into());
    };
    let [page] = map.pages() else {
        return Err("the HUD atlas expects one page".into());
    };
    Ok((sprite, page.clone()))
}

pub(super) fn fonts(assets: &mut FsAssetProvider) -> Result<TextLayoutCache> {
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

pub(super) fn read_asset(assets: &mut FsAssetProvider, uri: &str) -> Result<AssetBytes> {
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
