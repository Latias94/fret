use std::fmt;

use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, PhysicalKey, ShortcutPlatform, UiCue,
    UiTree, layout::ViewportMetrics, paint::PaintCache,
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    runtime::MountedBundle,
};
use fret_render::{DrawList, MaterialId, UiSurface};
use wasm_bindgen::prelude::{JsError, wasm_bindgen};

use super::{HudInput, gamepad, mount_hud, ui_text};

pub(super) fn shortcut_platform(platform: &str) -> ShortcutPlatform {
    let platform = platform.to_ascii_lowercase();
    if ["mac", "iphone", "ipad", "ipod"]
        .iter()
        .any(|name| platform.starts_with(name))
    {
        ShortcutPlatform::MacOs
    } else {
        ShortcutPlatform::Control
    }
}

pub(super) fn key_event(
    key: &str,
    code: &str,
    modifiers: u8,
    down: bool,
    repeat: bool,
) -> InputEvent {
    let stroke = KeyStroke {
        key: logical_key(key),
        physical_key: physical_key(code),
        modifiers: Modifiers {
            shift: modifiers & 1 != 0,
            ctrl: modifiers & 2 != 0,
            alt: modifiers & 4 != 0,
            meta: modifiers & 8 != 0,
            ..Modifiers::default()
        },
    };
    if down {
        InputEvent::KeyDown { stroke, repeat }
    } else {
        InputEvent::KeyUp { stroke }
    }
}

fn logical_key(key: &str) -> KeyCode {
    use KeyCode::*;

    match key {
        "ArrowUp" => Arrow(NavDirection::Up),
        "ArrowDown" => Arrow(NavDirection::Down),
        "ArrowLeft" => Arrow(NavDirection::Left),
        "ArrowRight" => Arrow(NavDirection::Right),
        "Enter" => Enter,
        "Escape" => Escape,
        "Tab" => Tab,
        " " => Space,
        "Backspace" => Backspace,
        "Delete" => Delete,
        "Home" => Home,
        "End" => End,
        "PageUp" => PageUp,
        "PageDown" => PageDown,
        "ContextMenu" => ContextMenu,
        "Alt" | "AltGraph" | "CapsLock" | "Control" | "Fn" | "FnLock" | "Meta" | "NumLock"
        | "ScrollLock" | "Shift" | "Super" => Modifier,
        "Dead" => Dead(None),
        _ if key.chars().next().is_some_and(|ch| !ch.is_control())
            && (key.len() == 1 || !key.is_ascii()) =>
        {
            Character(key.into())
        }
        _ => function_number(key).map_or(Unidentified, Function),
    }
}

fn function_number(code: &str) -> Option<u8> {
    let number = code.strip_prefix('F')?.parse().ok()?;
    (1..=24).contains(&number).then_some(number)
}

fn physical_key(code: &str) -> Option<PhysicalKey> {
    // KeyboardEvent.code names the hardware position. Fret stores USB HID usage IDs.
    let usage = match code.as_bytes() {
        [b'K', b'e', b'y', key @ b'A'..=b'Z']
        | [b'D', b'i', b'g', b'i', b't', key @ b'0'..=b'9'] => {
            return PhysicalKey::from_ascii(*key);
        }
        [b'N', b'u', b'm', b'p', b'a', b'd', key @ b'1'..=b'9'] => 0x59 + u16::from(*key - b'1'),
        _ => match code {
            "Enter" => 0x28,
            "Escape" => 0x29,
            "Backspace" => 0x2a,
            "Tab" => 0x2b,
            "Space" => 0x2c,
            "Minus" => 0x2d,
            "Equal" => 0x2e,
            "BracketLeft" => 0x2f,
            "BracketRight" => 0x30,
            "Backslash" => 0x31,
            "Semicolon" => 0x33,
            "Quote" => 0x34,
            "Backquote" => 0x35,
            "Comma" => 0x36,
            "Period" => 0x37,
            "Slash" => 0x38,
            "CapsLock" => 0x39,
            "PrintScreen" => 0x46,
            "ScrollLock" => 0x47,
            "Pause" => 0x48,
            "Insert" => 0x49,
            "Home" => 0x4a,
            "PageUp" => 0x4b,
            "Delete" => 0x4c,
            "End" => 0x4d,
            "PageDown" => 0x4e,
            "ArrowRight" => 0x4f,
            "ArrowLeft" => 0x50,
            "ArrowDown" => 0x51,
            "ArrowUp" => 0x52,
            "NumLock" => 0x53,
            "NumpadDivide" => 0x54,
            "NumpadMultiply" => 0x55,
            "NumpadSubtract" => 0x56,
            "NumpadAdd" => 0x57,
            "NumpadEnter" => 0x58,
            "Numpad0" => 0x62,
            "NumpadDecimal" => 0x63,
            "IntlBackslash" => 0x64,
            "ContextMenu" => 0x65,
            "NumpadEqual" => 0x67,
            "IntlRo" => 0x87,
            "KanaMode" => 0x88,
            "IntlYen" => 0x89,
            "Convert" => 0x8a,
            "NonConvert" => 0x8b,
            "ControlLeft" => 0xe0,
            "ShiftLeft" => 0xe1,
            "AltLeft" => 0xe2,
            "MetaLeft" => 0xe3,
            "ControlRight" => 0xe4,
            "ShiftRight" => 0xe5,
            "AltRight" => 0xe6,
            "MetaRight" => 0xe7,
            _ => match function_number(code)? {
                number @ 1..=12 => 0x3a + u16::from(number - 1),
                number => 0x68 + u16::from(number - 13),
            },
        },
    };
    Some(PhysicalKey(usage))
}

#[wasm_bindgen]
#[derive(Debug)]
pub struct BrowserCue {
    cue: UiCue,
}

#[wasm_bindgen]
impl BrowserCue {
    #[wasm_bindgen(getter)]
    pub fn source(&self) -> u64 {
        self.cue.source.semantics_id()
    }
    #[wasm_bindgen(getter)]
    pub fn seat(&self) -> u32 {
        self.cue.seat.0
    }
    #[wasm_bindgen(getter)]
    pub fn id(&self) -> String {
        self.cue.cue.0.to_string()
    }
    #[wasm_bindgen(getter)]
    pub fn trigger(&self) -> String {
        format!("{:?}", self.cue.trigger)
    }
    #[wasm_bindgen(getter)]
    pub fn source_kind(&self) -> String {
        format!("{:?}", self.cue.source_kind)
    }
    #[wasm_bindgen(getter)]
    pub fn haptic(&self) -> String {
        format!("{:?}", self.cue.haptic)
    }
    #[wasm_bindgen(getter)]
    pub fn param(&self) -> Option<f32> {
        self.cue.param
    }
    #[wasm_bindgen(getter)]
    pub fn screen_x(&self) -> f32 {
        self.cue.screen_pos[0]
    }
    #[wasm_bindgen(getter)]
    pub fn screen_y(&self) -> f32 {
        self.cue.screen_pos[1]
    }
}

#[wasm_bindgen]
#[derive(Debug)]
pub struct BrowserRumble {
    pub index: u32,
    pub duration: u32,
    pub magnitude: f64,
}

impl HudInput {
    pub(super) fn drain_browser_cues(&mut self) -> Vec<BrowserCue> {
        self.cues.drain(..).map(|cue| BrowserCue { cue }).collect()
    }

    pub(super) fn browser_rumbles(&mut self, now_ms: f64) -> Vec<BrowserRumble> {
        self.gamepads
            .rumbles(now_ms)
            .map(|(index, haptic)| BrowserRumble {
                index,
                duration: gamepad::RUMBLE_DURATION_MS,
                magnitude: gamepad::rumble_strength(haptic),
            })
            .collect()
    }
}

/// Runs the example's authored HUD, input and cue adapters without a canvas for Node tests.
#[wasm_bindgen]
pub struct BrowserInputProbe {
    tree: UiTree,
    store: DataStore,
    mounted: MountedBundle,
    text: fret_core::text::TextLayoutCache,
    paint: PaintCache,
    list: DrawList,
    input: HudInput,
}

impl fmt::Debug for BrowserInputProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserInputProbe").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl BrowserInputProbe {
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str) -> Result<BrowserInputProbe, JsError> {
        let (tree, store, mounted) =
            mount_hud(source, [MaterialId(1), MaterialId(2)]).map_err(js_error)?;
        let mut probe = Self {
            tree,
            store,
            mounted,
            text: ui_text(),
            paint: PaintCache::new(),
            list: DrawList::new(),
            input: HudInput::default(),
        };
        probe.frame(0.0)?;
        Ok(probe)
    }

    pub fn frame(&mut self, dt: f32) -> Result<(), JsError> {
        self.mounted
            .flush(&mut self.tree, &mut self.store)
            .map_err(js_error)?;
        let surface = UiSurface::ScreenOverlay {
            width: 960.0,
            height: 600.0,
            scale_factor: 1.0,
        };
        let input = SurfaceFrameInput::new(
            self.mounted.root(),
            ViewportMetrics::new([960.0, 600.0]),
            1.0,
            dt.max(0.0),
        )
        .for_surface(surface);
        SurfaceFrame {
            tree: &mut self.tree,
            store: &mut self.store,
            text: &mut self.text,
            paint_cache: &mut self.paint,
            draw_list: &mut self.list,
        }
        .finish(input, |layout, tree, text| {
            layout.layout(tree, text);
            None
        });
        Ok(())
    }

    pub fn set_shortcut_platform(&mut self, platform: &str) {
        self.tree.set_shortcut_platform(shortcut_platform(platform));
    }

    pub fn keyboard(
        &mut self,
        key: &str,
        code: &str,
        modifiers: u8,
        down: bool,
        repeat: bool,
    ) -> bool {
        let event = key_event(key, code, modifiers, down, repeat);
        self.tree
            .dispatch(self.mounted.root(), event, Default::default())
            .consumed
    }

    /// Byte range of the focused text selection, or an empty array when focus is elsewhere.
    pub fn selection(&self) -> Vec<u32> {
        self.tree
            .focused()
            .and_then(|id| self.tree.text_edit(id))
            .map_or_else(Vec::new, |edit| {
                let selection = edit.selection();
                vec![selection.start as u32, selection.end as u32]
            })
    }

    pub fn gamepad_sample(
        &mut self,
        index: u32,
        id: &str,
        buttons: u8,
        x: f32,
        y: f32,
        focused: bool,
    ) {
        self.input.gamepads.sample(
            &mut self.tree,
            self.mounted.root(),
            gamepad::Sample {
                index,
                buttons,
                stick: [x, y],
            },
            focused,
            || gamepad::glyph_family(id, None, None),
        );
        self.input.collect_cues(&mut self.tree);
    }

    pub fn gamepad_disconnect(&mut self, index: u32) {
        self.input.gamepads.disconnect(&mut self.tree, index);
    }

    pub fn drain_cues(&mut self) -> Vec<BrowserCue> {
        self.input.collect_cues(&mut self.tree);
        self.input.drain_browser_cues()
    }

    pub fn next_rumbles(&mut self, now_ms: f64) -> Vec<BrowserRumble> {
        self.input.browser_rumbles(now_ms)
    }
}

pub(super) fn js_error(error: impl fmt::Display) -> JsError {
    JsError::new(&error.to_string())
}
