#![deny(unsafe_code)]
#![cfg(target_arch = "wasm32")]

#[allow(unsafe_code)]
mod allocations;
mod input;
mod present;
mod session;
mod source;

use std::{fmt::Display, sync::atomic::Ordering::Relaxed};

use fret_core::{
    InputEvent, PointerId,
    input::{ClipboardRequest, PointerPhase},
    text::TextLayoutCache,
};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use web_sys::Performance;

use session::{Session, Size, Survivors};
use source::{Diagnostic, Highlight};

fn error(message: impl Display) -> JsError {
    JsError::new(&message.to_string())
}

#[wasm_bindgen]
pub struct WebPlayer {
    session: Session,
    performance: Performance,
    clipboard: Option<ClipboardRequest>,
    highlight: bool,
}

#[wasm_bindgen]
pub struct TickSample {
    pub tick_cpu_us: f64,
    pub steady_alloc_bytes: u32,
    pub repainted: bool,
}

#[derive(Serialize)]
struct ReloadResult {
    diagnostics: Vec<Diagnostic>,
    highlights: Vec<Highlight>,
    survivors: Option<Survivors>,
}

#[wasm_bindgen]
impl WebPlayer {
    #[wasm_bindgen(constructor)]
    pub fn new(
        ui_font: &[u8],
        mono_font: &[u8],
        mode: &str,
        mac_keys: bool,
    ) -> Result<Self, JsError> {
        let performance = web_sys::window()
            .and_then(|window| window.performance())
            .ok_or_else(|| error("Browser performance clock unavailable"))?;
        let (highlight, trusted) = match mode {
            "playground" => (true, false),
            "gallery" | "story" => (false, true),
            _ => return Err(error("Unknown player mode")),
        };
        let mut text = TextLayoutCache::new();
        if [ui_font, mono_font]
            .into_iter()
            .any(|font| text.register_font_bytes(font) == 0)
        {
            return Err(error("Fret font registration failed"));
        }
        Ok(Self {
            session: Session::new(text, mac_keys, trusted),
            performance,
            clipboard: None,
            highlight,
        })
    }

    pub fn resize(&mut self, width: f32, height: f32, dpr: f32) {
        if [width, height, dpr].into_iter().all(f32::is_finite) {
            self.session.resize(Size::new(width, height, dpr));
        }
    }

    pub fn preferences(&mut self, theme: &str, rtl: bool) {
        self.session.preferences(theme, rtl);
    }

    pub fn reload(&mut self, code: &str, include_highlights: bool) -> Result<JsValue, JsError> {
        let mut result = ReloadResult {
            diagnostics: Vec::new(),
            highlights: Vec::new(),
            survivors: None,
        };
        match source::read(
            code,
            &self.session.policy,
            &mut result.highlights,
            self.highlight && include_highlights,
        ) {
            Ok(blueprint) => match self.session.reload(blueprint) {
                Ok(survivors) => result.survivors = survivors,
                Err(diagnostic) => result.diagnostics.push(diagnostic),
            },
            Err(diagnostics) => result.diagnostics = diagnostics,
        }
        serde_wasm_bindgen::to_value(&result).map_err(error)
    }

    pub fn frame(&mut self, timestamp_ms: f64) -> Result<TickSample, JsError> {
        let start = self.performance.now();
        let before = allocations::BYTES.load(Relaxed);
        let result = self.session.tick(timestamp_ms);
        let bytes = allocations::BYTES.load(Relaxed).wrapping_sub(before);
        let elapsed = (self.performance.now() - start) * 1_000.0;
        let frame = result.map_err(error)?;
        Ok(TickSample {
            tick_cpu_us: elapsed,
            steady_alloc_bytes: bytes as u32,
            repainted: frame.repainted,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pointer(
        &mut self,
        kind: &str,
        id: u32,
        phase: &str,
        button: i16,
        xy: &[f32],
        delta: &[f32],
    ) -> bool {
        let id = input::pointer_id(kind, id);
        let button = input::pointer_button(button);
        let event = match (phase, xy, delta) {
            ("pointercancel", _, _) => InputEvent::PointerCancel { id },
            ("pointerleave", _, _) => InputEvent::PointerLeave { id },
            ("pointerdown", &[x, y], _) => PointerPhase::Down(button).at(id, [x, y]),
            ("pointerup", &[x, y], _) => PointerPhase::Up(button).at(id, [x, y]),
            ("pointermove", &[x, y], &[dx, dy]) => PointerPhase::Move([dx, dy]).at(id, [x, y]),
            _ => return false,
        };
        self.session.input(event).consumed
    }

    pub fn wheel(&mut self, x: f32, y: f32, dx: f32, dy: f32, bits: u8) -> bool {
        self.session
            .input(
                PointerPhase::Wheel([dx, dy], input::modifiers(bits)).at(PointerId::Mouse, [x, y]),
            )
            .consumed
    }

    pub fn keyboard(&mut self, key: &str, code: &str, bits: u8, down: bool, repeat: bool) -> u8 {
        let response = self
            .session
            .input(input::keyboard(key, code, bits, down, repeat));
        if down {
            self.clipboard = response.clipboard;
        }
        u8::from(response.consumed)
            | (u8::from(response.accepts_text) << 1)
            | (u8::from(response.clipboard.is_some()) << 2)
    }

    pub fn clipboard_text(&self) -> Option<String> {
        self.clipboard
            .and_then(|request| self.session.tree.clipboard_text(request))
            .map(str::to_owned)
    }

    pub fn finish_cut(&mut self) {
        if let Some(request) = self.clipboard.take() {
            let _ = self.session.tree.confirm_clipboard_cut(request);
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(request) = self.clipboard.take() {
            let _ = self.session.tree.apply_clipboard_paste(request, text);
        } else {
            self.text_commit(text);
        }
    }

    pub fn window_focus(&mut self, focus: bool) {
        if !focus {
            self.clipboard = None;
        }
        self.session.input(InputEvent::WindowFocus(focus));
    }

    pub fn text_commit(&mut self, text: &str) -> bool {
        self.session
            .input(InputEvent::TextCommit(text.into()))
            .consumed
    }

    pub fn preedit(&mut self, text: &str) {
        self.session.input(InputEvent::ImePreedit {
            text: text.into(),
            selection_utf16: None,
        });
    }

    pub fn cancel_ime(&mut self) {
        self.session.cancel_ime();
    }

    pub fn editor(&mut self) -> Result<JsValue, JsError> {
        serde_wasm_bindgen::to_value(&self.session.editor_info()).map_err(error)
    }

    pub fn focus_callsign(&mut self) -> bool {
        self.session.focus_callsign()
    }

    pub fn shield_max(&mut self, max: u32) {
        self.session.set_shield_max(i64::from(max));
    }

    pub fn zero_divisor_faults(&self) -> f64 {
        self.session.zero_divisor_faults() as f64
    }
}
