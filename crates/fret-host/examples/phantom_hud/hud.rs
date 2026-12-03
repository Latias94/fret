//! Shared retained scene and input loop for the window and both acceptance tests.

use std::{sync::Arc, time::Duration};

use fret_base::{BaseRuntime, ControlEvent, ControlInput};
use fret_core::{
    ChangeSource, InputEvent, InputResponse, KeyCode, KeyStroke, NodeId, PathId, PointerButton,
    PointerId, SeatId, UiAction, UiTree,
    input::{CueTrigger, DispatchOptions, GamepadAxis},
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{Blob, TextLayoutCache},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};
use fret_render::{AlphaHitMask, DrawList, SpriteRadialFill, UiSurface};

use super::art::{self, SpriteArt};

pub const SIZE: [u32; 2] = [1152, 704];
pub const SLOT: u32 = 8;
const SOURCE: &str = include_str!("../../../../examples/phantom_hud.fret");
const LINE: &str =
    "The sentinel is splitting the gate. Wait for the flare, then drive your blade into the fault.";
const COOLDOWN: f32 = 3.0;
const DEADZONE: f32 = 0.38;
const CUTIN_TIME: f32 = 1.4;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct Hud {
    pub tree: UiTree,
    pub text: TextLayoutCache,
    pub list: DrawList,
    pub sprites: [SpriteArt; 5],
    pub yaw: f32,
    pub arena: NodeId,
    pub arena_presses: u32,
    pub ultimates: u32,
    pub last_skill: Option<UiValue>,
    store: DataStore,
    mount: MountedBlueprint,
    base: BaseRuntime,
    paint: PaintCache,
    actions: Vec<UiAction>,
    crest: NodeId,
    ultimate: NodeId,
    cooldown: NodeId,
    crest_mask: AlphaHitMask,
    paths: Paths,
    frame: u64,
    charge: f32,
    hp: u32,
    dialogue_chars: Option<f32>,
    dialogue_copy: Option<NodeId>,
    cutin_time: Option<f32>,
    paused: bool,
    wheel: bool,
    active_drag: Option<PointerId>,
    mouse: Option<[f32; 2]>,
}

struct Paths {
    hp_bar: PathId,
    hp_label: PathId,
    sentinel_bar: PathId,
    filter: PathId,
    cooldown_label: PathId,
    skill_label: PathId,
    hold_bar: PathId,
    dialogue: PathId,
    cutin: PathId,
    paused: PathId,
    wheel: PathId,
}

fn set(store: &mut DataStore, path: &str, value: impl Into<UiValue>) -> PathId {
    let path = store.path(path);
    let _ = store.set(path, value.into());
    path
}

impl Hud {
    pub fn new() -> Result<Self> {
        let mut tree = UiTree::new();
        tree.set_cue_capacity(32);
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let sprites = art::sprites();
        let crest = &sprites[0];
        let crest_mask = AlphaHitMask::from_rgba8(crest.size[0], crest.size[1], &crest.rgba, 128)
            .ok_or("invalid crest art")?;
        for (path, id) in [
            ("hud.crest", art::CREST),
            ("hud.ring", art::RING),
            ("hud.frame", art::FRAME),
            ("hud.portrait", art::PORTRAIT),
            ("hud.mask", art::MASK),
        ] {
            set(&mut store, path, UiValue::Texture(id));
        }
        set(&mut store, "hud.frame_insets", UiValue::Vec4([7.0; 4]));
        set(&mut store, "hud.line", LINE);
        let paths = Paths {
            hp_bar: set(&mut store, "hud.hp_bar", "87%"),
            hp_label: set(&mut store, "hud.hp_label", "087"),
            sentinel_bar: set(&mut store, "hud.sentinel_bar", "74%"),
            filter: set(&mut store, "hud.filter", "none"),
            cooldown_label: set(&mut store, "hud.cooldown_label", "Recharging"),
            skill_label: set(&mut store, "hud.skill_label", "RIFT / EDGE"),
            hold_bar: set(&mut store, "hud.hold_bar", UiValue::F64(0.0)),
            dialogue: set(&mut store, "hud.dialogue", UiValue::Bool(false)),
            cutin: set(&mut store, "hud.cutin", UiValue::Bool(false)),
            paused: set(&mut store, "hud.paused", UiValue::Bool(false)),
            wheel: set(&mut store, "hud.wheel", UiValue::Bool(false)),
        };
        let mount = base.mount(
            &mut tree,
            &mut store,
            parse_blueprint(SOURCE)?,
            "PhantomHud",
            Default::default(),
        )?;
        let mut text = TextLayoutCache::new();
        for font in [
            ttf_noto_sans::REGULAR,
            ttf_noto_sans::BOLD,
            ttf_noto_sans::BOLD_ITALIC,
        ] {
            text.register_font_blob(Blob::new(Arc::new(font)));
        }
        let find = |key| mount.live_nodes().find(|&id| tree.key(id) == Some(key));
        let crest = find("crest").ok_or("HUD crest missing")?;
        let cooldown = find("cooldown").ok_or("HUD cooldown missing")?;
        let arena = find("arena").ok_or("HUD arena slot missing")?;
        let ultimate = find("ult-trigger").ok_or("HUD hold trigger missing")?;
        Ok(Self {
            tree,
            text,
            store,
            mount,
            base,
            sprites,
            crest,
            ultimate,
            arena,
            cooldown,
            crest_mask,
            paths,
            list: DrawList::with_capacity(160, 1024),
            paint: PaintCache::new(),
            actions: Vec::new(),
            yaw: -0.18,
            arena_presses: 0,
            ultimates: 0,
            last_skill: None,
            frame: 0,
            charge: 0.72,
            hp: 87,
            dialogue_chars: None,
            dialogue_copy: None,
            cutin_time: None,
            paused: false,
            wheel: false,
            active_drag: None,
            mouse: None,
        })
    }

    pub fn root(&self) -> NodeId {
        self.mount.root()
    }

    pub fn node(&self, key: &str) -> Option<NodeId> {
        self.mount
            .live_nodes()
            .find(|&id| self.tree.key(id) == Some(key))
    }

    pub fn cutin_active(&self) -> bool {
        self.cutin_time.is_some()
    }

    pub fn accessibility_action(
        &mut self,
        bridge: &fret_a11y::Accessibility,
        request: accesskit::ActionRequest,
    ) {
        let root = self.root();
        if let fret_a11y::ActionResult::Widget(request) = bridge.action(&mut self.tree, request) {
            self.base.dispatch_semantic(
                &mut self.tree,
                &mut self.store,
                root,
                SeatId::PRIMARY,
                request,
            );
        }
        self.drain_actions();
    }

    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.tree.set_reduced_motion(reduced);
    }

    pub fn advance(&mut self, surface: UiSurface, dt: Duration) -> Result<()> {
        self.frame += 1;
        self.base
            .advance(&mut self.tree, &mut self.store, self.frame, dt);
        let seconds = dt.as_secs_f32();
        let _ = self.tree.tick_animations(seconds);
        self.drain_actions();
        let reduced = self.tree.reduced_motion();
        if !self.paused {
            if !reduced {
                self.yaw = (self.yaw + 0.35 * seconds).rem_euclid(std::f32::consts::TAU);
            }
            if self.charge < 1.0 {
                self.charge = (self.charge + seconds / COOLDOWN).min(1.0);
                if self.charge == 1.0 {
                    let _ = self.store.set(self.paths.cooldown_label, "Ready".into());
                }
                self.tree.set_sprite_radial_fill(
                    self.cooldown,
                    Some(SpriteRadialFill {
                        amount: self.charge,
                        start_angle: 0.0,
                        clockwise: true,
                    }),
                )?;
            }
        }
        let reveal = self.dialogue_chars.as_mut().map(|visible| {
            let total = LINE.len() as f32;
            *visible = if reduced {
                total
            } else {
                (*visible + 37.0 * seconds).min(total)
            };
            *visible as i64
        });
        if let Some(elapsed) = &mut self.cutin_time {
            *elapsed += seconds;
            if *elapsed >= CUTIN_TIME {
                self.cutin_time = None;
                let _ = self.store.set(self.paths.cutin, UiValue::Bool(false));
            }
        }
        let hold_progress = self
            .tree
            .state_attr(self.ultimate, "data-progress")
            .and_then(|progress| progress.parse::<f64>().ok())
            .unwrap_or(0.0);
        let _ = self
            .store
            .set(self.paths.hold_bar, UiValue::F64(232.0 * hold_progress));
        self.flush()?;
        if let Some(count) = reveal {
            // The authored mode keeps shaping intact. Advance this paint-only value directly
            // on the retained text node, using the frame clock rather than a store transaction.
            if self.dialogue_copy.is_none() {
                self.dialogue_copy = self.node("dialogue-copy");
            }
            if let Some(id) = self.dialogue_copy {
                let _ = self
                    .tree
                    .node_mut(id)?
                    .apply_property("visible-chars", &UiValue::I64(count));
            }
        }
        let root = self.root();
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new(surface.logical_size().into()))
                .for_surface(surface)
                .with_text(&mut self.text, surface.scale_factor()),
        );
        self.base.sync_layout(&mut self.tree);
        extract_draw_list(
            &self.tree,
            root,
            &mut self.text,
            &mut self.paint,
            surface.scale_factor(),
            &mut self.list,
        );
        self.tree.clear_dirty();
        Ok(())
    }

    pub fn dispatch(&mut self, event: InputEvent) -> Result<InputResponse> {
        let root = self.root();
        let seat = event.seat();
        let key = match &event {
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if !stroke.modifiers.shortcut() => Some(stroke.key.clone()),
            _ => None,
        };
        if key == Some(KeyCode::Space) && !self.wheel {
            let _ = self.tree.set_focus_in(root, self.ultimate);
        }
        let confirm = matches!(key, Some(KeyCode::Enter | KeyCode::GamepadSouth))
            || matches!(event, InputEvent::Confirm { .. });
        let confirming_wheel = confirm && self.wheel;
        let right_stick = matches!(
            event,
            InputEvent::GamepadAxis {
                axis: GamepadAxis::RightStickX | GamepadAxis::RightStickY,
                ..
            }
        );
        let drag = match event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                ..
            } => Some((id, None)),
            InputEvent::PointerMove { id, delta, .. } if self.active_drag == Some(id) => {
                Some((id, Some(delta[0])))
            }
            InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            }
            | InputEvent::PointerCancel { id }
            | InputEvent::PointerLeave { id }
                if self.active_drag == Some(id) =>
            {
                self.active_drag = None;
                None
            }
            InputEvent::WindowFocus(false) => {
                self.active_drag = None;
                self.set_wheel(false);
                None
            }
            _ => None,
        };
        let crest = self.crest;
        let mask = &self.crest_mask;
        let tree = &self.tree;
        // The filter is evaluated synchronously against node-local hit coordinates. The mapping
        // can be sampled against the crest before dispatch without borrowing the mutating tree.
        let sample = match event {
            InputEvent::PointerDown { id, point, .. }
            | InputEvent::PointerMove { id, point, .. }
            | InputEvent::PointerUp { id, point, .. } => {
                if id == PointerId::Mouse {
                    self.mouse = Some(point);
                }
                Some(point)
            }
            InputEvent::PointerCancel {
                id: PointerId::Mouse,
            }
            | InputEvent::PointerLeave {
                id: PointerId::Mouse,
            }
            | InputEvent::WindowFocus(false) => {
                self.mouse = None;
                None
            }
            _ => self.mouse,
        };
        let crest_uv = sample
            .and_then(|point| tree.world_homography(crest)?.unproject(point))
            .and_then(|local| {
                tree.sprite_point_to_uv(crest, local, mask.size().map(|n| n as f32), None)
            });
        let crest_hit = crest_uv.is_none_or(|uv| mask.hit_uv(uv));
        let filter = |node, _local| node != crest || crest_hit;
        let options = DispatchOptions {
            hit_filter: Some(&filter),
            ..Default::default()
        };
        let response = if confirming_wheel {
            let source = if matches!(key, Some(KeyCode::GamepadSouth))
                || matches!(event, InputEvent::Confirm { .. })
            {
                ChangeSource::Gamepad
            } else {
                ChangeSource::Keyboard
            };
            if let Some(target) = self.node("wheel") {
                self.base.handle(
                    &mut self.tree,
                    &mut self.store,
                    root,
                    ControlInput {
                        source,
                        target,
                        seat,
                        event: ControlEvent::Activate,
                    },
                );
            }
            InputResponse {
                consumed: true,
                ..Default::default()
            }
        } else {
            self.base
                .dispatch(&mut self.tree, &mut self.store, root, event, options)
        };
        if let Some((id, dx)) = drag {
            if let Some(dx) = dx {
                self.yaw = (self.yaw + 0.008 * dx).rem_euclid(std::f32::consts::TAU);
            } else if !response.consumed && !self.paused {
                self.active_drag = Some(id);
                self.arena_presses += 1;
            }
        }
        match key {
            Some(KeyCode::Character(c)) if c.eq_ignore_ascii_case("r") => self.toggle_dialogue(),
            Some(KeyCode::Character(c)) if c.eq_ignore_ascii_case("m") => {
                self.set_reduced_motion(!self.tree.reduced_motion())
            }
            Some(KeyCode::Escape | KeyCode::GamepadEast) if self.wheel => self.set_wheel(false),
            Some(KeyCode::Escape | KeyCode::GamepadStart) => self.toggle_pause(),
            _ => {}
        }
        if right_stick {
            self.aim_right_stick(seat)?;
        }
        self.drain_actions();
        Ok(response)
    }

    fn aim_right_stick(&mut self, seat: SeatId) -> Result<()> {
        let vector = [GamepadAxis::RightStickX, GamepadAxis::RightStickY]
            .map(|axis| self.tree.gamepad_axis(seat, axis));
        if !self.wheel && vector[0].hypot(vector[1]) > DEADZONE {
            let root = self.root();
            let _ = self.tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::GamepadR3, Default::default()),
                    repeat: false,
                },
                Default::default(),
            );
            self.set_wheel(true);
            self.flush()?;
        }
        let surface = self.root();
        if let Some(id) = self.node("wheel").and_then(|node| self.base.control(node)) {
            self.base
                .aim_radial_menu(&mut self.tree, surface, seat, id, vector, DEADZONE);
        }
        Ok(())
    }

    fn drain_actions(&mut self) {
        self.store
            .resolve_authored_events(&mut self.tree, |_, _, _| false);
        let mut actions = std::mem::take(&mut self.actions);
        actions.extend(self.tree.drain_actions());
        for action in actions.drain(..) {
            let Some(UiAction::Trigger {
                action,
                source,
                source_kind,
                seat,
                ..
            }) = self.store.route_action(self.tree.id(), action)
            else {
                continue;
            };
            match self.store.action_interner().resolve(action) {
                Some("phantom.strike") => {
                    self.hp = if self.hp == 0 {
                        87
                    } else {
                        self.hp.saturating_sub(31)
                    };
                    let _ = self
                        .store
                        .set(self.paths.hp_bar, format!("{}%", self.hp).as_str().into());
                    let _ = self.store.set(
                        self.paths.hp_label,
                        format!("{:03}", self.hp).as_str().into(),
                    );
                    self.update_filter();
                    self.reset_cooldown();
                }
                Some("phantom.relay") => self.toggle_dialogue(),
                Some("phantom.wheel") => self.set_wheel(!self.wheel),
                Some("phantom.pause") => self.toggle_pause(),
                Some("phantom.ultimate") => {
                    self.ultimates += 1;
                    self.cutin_time = Some(0.0);
                    let _ = self.store.set(self.paths.cutin, UiValue::Bool(true));
                    let _ = self.store.set(self.paths.sentinel_bar, "22%".into());
                    let point = self.tree.visual_bounds(source).map_or([0.0; 2], |bounds| {
                        [
                            bounds.x + bounds.width * 0.5,
                            bounds.y + bounds.height * 0.5,
                        ]
                    });
                    let _ = self
                        .tree
                        .emit_cue(source, CueTrigger::Click, source_kind, seat, point);
                    self.reset_cooldown();
                }
                _ => {}
            }
        }
        self.actions = actions;
        if self.wheel
            && let Some(choice) = self
                .node("wheel")
                .and_then(|node| self.base.control(node))
                .and_then(|id| self.base.state(id))
                .map(|control| control.accepted_value())
                .filter(|value| value.as_str().is_some())
        {
            let _ = self.store.set(
                self.paths.skill_label,
                format!("RIFT / {}", choice.as_str().unwrap_or_default())
                    .as_str()
                    .into(),
            );
            self.last_skill = Some(choice.clone());
            self.set_wheel(false);
            self.reset_cooldown();
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)?;
        Ok(())
    }

    fn set_wheel(&mut self, open: bool) {
        self.wheel = open;
        if !open {
            let surface = self.root();
            if let Some(id) = self.node("wheel").and_then(|node| self.base.control(node)) {
                self.base.clear_radial_aims(&mut self.tree, id, surface);
            }
        }
        let _ = self.store.set(self.paths.wheel, UiValue::Bool(open));
    }

    fn toggle_dialogue(&mut self) {
        let open = self.dialogue_chars.is_none();
        self.dialogue_chars = open.then_some(0.0);
        self.dialogue_copy = None;
        let _ = self.store.set(self.paths.dialogue, UiValue::Bool(open));
    }

    fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        let _ = self
            .store
            .set(self.paths.paused, UiValue::Bool(self.paused));
        self.update_filter();
    }

    fn update_filter(&mut self) {
        let filter = match (self.paused, self.hp) {
            (true, _) | (_, 0) => "grayscale(1)",
            (_, 1..=25) => "saturate(0.25)",
            _ => "none",
        };
        let _ = self.store.set(self.paths.filter, filter.into());
    }

    fn reset_cooldown(&mut self) {
        self.charge = 0.02;
        let _ = self
            .store
            .set(self.paths.cooldown_label, "Recharging".into());
    }
}
