use std::time::Duration;

use fret_core::{InputEvent, text::TextLayoutCache};
use fret_render::UiSurface;
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

#[path = "../../../../crates/fret-host/examples/phantom_hud/art.rs"]
mod art;
#[path = "../../../../crates/fret-host/examples/phantom_hud/mesh.rs"]
mod mesh;
mod sprite_bundle {
    include!(concat!(env!("OUT_DIR"), "/sprite_bundle.rs"));
}
// The native HUD includes a probe used by its desktop-only GPU tests.
#[cfg_attr(test, allow(dead_code))]
mod hud {
    include!(concat!(env!("OUT_DIR"), "/phantom_hud.rs"));
}
mod gpu {
    include!(concat!(env!("OUT_DIR"), "/phantom_gpu.rs"));
}
#[path = "../game_input.rs"]
mod game_input;
#[path = "../gpu_canvas.rs"]
mod gpu_canvas;

use gpu_canvas::{GpuCanvas, error};
use hud::{Hud, SIZE};

const SURFACE: UiSurface = UiSurface::ScreenOverlay {
    width: SIZE[0] as f32,
    height: SIZE[1] as f32,
    scale_factor: 1.0,
};

#[wasm_bindgen]
pub struct BrowserPhantom {
    output: GpuCanvas,
    hud: Hud,
    gpu: gpu::Gpu,
}

#[wasm_bindgen]
impl BrowserPhantom {
    pub async fn create(
        canvas: HtmlCanvasElement,
        source: String,
        font: &[u8],
        reduced: bool,
    ) -> Result<BrowserPhantom, JsError> {
        let mut text = TextLayoutCache::new();
        if text.register_font_bytes(font) == 0 {
            return Err(error("Could not register the HUD font"));
        }
        let mut hud = Hud::new(&source, text).map_err(error)?;
        hud.set_reduced_motion(reduced);
        hud.advance(SURFACE, Duration::ZERO).map_err(error)?;
        let output = GpuCanvas::create(canvas, SIZE).await?;
        let gpu = gpu::Gpu::new(
            &output.adapter,
            output.device.clone(),
            output.queue.clone(),
            output.format,
            &hud,
            SURFACE,
        )
        .await
        .map_err(error)?;
        Ok(Self { output, hud, gpu })
    }

    pub fn frame(&mut self, dt: f32) -> Result<bool, JsError> {
        self.hud
            .advance(SURFACE, Duration::from_secs_f32(dt.clamp(0.0, 0.05)))
            .map_err(error)?;
        self.output.frame(|view| {
            self.gpu
                .draw(&mut self.hud, view, SURFACE)
                .map(|_| ())
                .map_err(error)
        })
    }

    pub fn pointer(
        &mut self,
        phase: &str,
        kind: &str,
        id: u32,
        button: i16,
        xy: &[f32],
        delta: &[f32],
    ) -> Result<bool, JsError> {
        let Some(event) = game_input::pointer(phase, kind, id, button, xy, delta) else {
            return Ok(false);
        };
        self.hud
            .dispatch(event)
            .map(|response| response.consumed)
            .map_err(error)
    }

    pub fn keyboard(
        &mut self,
        key: &str,
        code: &str,
        modifiers: u8,
        down: bool,
        repeat: bool,
    ) -> Result<bool, JsError> {
        self.hud
            .dispatch(game_input::keyboard(key, code, modifiers, down, repeat))
            .map(|response| response.consumed)
            .map_err(error)
    }

    pub fn focus(&mut self, focused: bool) -> Result<(), JsError> {
        self.hud
            .dispatch(InputEvent::WindowFocus(focused))
            .map(|_| ())
            .map_err(error)
    }

    pub fn control_point(&self, key: &str) -> Option<Vec<f32>> {
        let bounds = self.hud.tree.visual_bounds(self.hud.node(key)?)?;
        Some(vec![
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ])
    }

    pub fn arena_presses(&self) -> u32 {
        self.hud.arena_presses
    }

    pub fn ultimates(&self) -> u32 {
        self.hud.ultimates
    }

    pub fn skill(&self) -> String {
        self.hud
            .last_skill
            .as_ref()
            .and_then(|value| value.as_str())
            .unwrap_or("EDGE")
            .to_owned()
    }
}
