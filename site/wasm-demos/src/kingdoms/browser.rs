use std::time::Duration;

use fret_core::{InputEvent, text::TextLayoutCache};
use fret_cpu::{CpuPixelFormat, CpuTarget, CpuTexture, CpuUiRenderer};
use fret_render::{DamageRegion, DrawCmd, DrawListCacheKey, TextureId, UiSurface};
use wasm_bindgen::{Clamped, JsCast, prelude::*};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

#[allow(dead_code)]
mod sprite_bundle {
    include!(concat!(env!("OUT_DIR"), "/sprite_bundle.rs"));
}
#[allow(dead_code)]
mod art {
    include!(concat!(env!("OUT_DIR"), "/kingdoms_art.rs"));
}
mod state {
    include!(concat!(env!("OUT_DIR"), "/kingdoms_state.rs"));

    impl Showcase {
        pub(super) fn browser_keyboard(&mut self, event: InputEvent) -> Result<bool> {
            let stroke = match &event {
                InputEvent::KeyDown { stroke, .. } | InputEvent::KeyUp { stroke } => stroke,
                _ => return self.dispatch(event).map(|response| response.consumed),
            };
            let menu_key = match &stroke.key {
                KeyCode::Arrow(NavDirection::Up | NavDirection::Down)
                | KeyCode::Enter
                | KeyCode::Space
                | KeyCode::Escape
                | KeyCode::Backspace => true,
                KeyCode::Character(key) => matches!(
                    key.as_str(),
                    "m" | "M"
                        | "r"
                        | "R"
                        | "s"
                        | "S"
                        | "q"
                        | "Q"
                        | "e"
                        | "E"
                        | "1"
                        | "2"
                        | "3"
                        | "4"
                ),
                _ => false,
            };
            if menu_key && !stroke.modifiers.shortcut() {
                // A command must not also activate a previously focused canvas button.
                if let InputEvent::KeyDown {
                    stroke,
                    repeat: false,
                } = event
                {
                    self.handle_key(stroke.key);
                }
                Ok(true)
            } else {
                self.dispatch(event).map(|response| response.consumed)
            }
        }
    }
}
mod gpu {
    include!(concat!(env!("OUT_DIR"), "/kingdoms_gpu.rs"));
}
#[path = "../game_input.rs"]
mod game_input;
#[path = "../gpu_canvas.rs"]
mod gpu_canvas;

use gpu_canvas::{GpuCanvas, error};
use state::{SIZE, Screen, Showcase};

const CPU_SCALE: f32 = 0.6;
const CPU_SIZE: [u32; 2] = [720, 405];

fn surface(scale_factor: f32) -> UiSurface {
    UiSurface::ScreenOverlay {
        width: SIZE[0] as f32,
        height: SIZE[1] as f32,
        scale_factor,
    }
}

#[wasm_bindgen]
pub struct BrowserKingdoms(Showcase);

#[wasm_bindgen]
impl BrowserKingdoms {
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str, font: &[u8], reduced: bool) -> Result<Self, JsError> {
        let mut text = TextLayoutCache::new();
        if text.register_font_bytes(font) == 0 {
            return Err(error("Could not register the Three Kingdoms font"));
        }
        let mut state = Showcase::new(source, text).map_err(error)?;
        state.tree.set_reduced_motion(reduced);
        if reduced {
            state.enter_main_menu_settled();
        }
        Ok(Self(state))
    }

    pub fn tick(&mut self, dt: f32, gpu: bool) -> Result<(), JsError> {
        self.0
            .advance(
                surface(if gpu { 1.0 } else { CPU_SCALE }),
                Duration::from_secs_f32(dt.clamp(0.0, 0.05)),
            )
            .map_err(error)
    }

    pub fn textures(&self) -> Vec<u32> {
        let mut ids: Vec<_> = self
            .0
            .list
            .commands()
            .iter()
            .filter_map(|command| match command {
                DrawCmd::Sprite { texture, .. } => Some(texture.0),
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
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
        self.0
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
        self.0
            .browser_keyboard(game_input::keyboard(key, code, modifiers, down, repeat))
            .map_err(error)
    }

    pub fn focus(&mut self, focused: bool) -> Result<(), JsError> {
        self.0
            .dispatch(InputEvent::WindowFocus(focused))
            .map(|_| ())
            .map_err(error)
    }

    pub fn select_hero(&mut self, index: usize) {
        self.0.select_hero(index);
    }

    pub fn open_menu(&mut self, index: usize) {
        self.0.open_subscreen(index);
    }

    pub fn screen(&self) -> String {
        match self.0.screen {
            Screen::Overworld => "map",
            Screen::Opening => "opening",
            Screen::MainMenu => "party",
            Screen::SubMenu(_) => "detail",
        }
        .into()
    }

    pub fn hero(&self) -> usize {
        self.0.hero_idx
    }

    pub fn menu(&self) -> usize {
        self.0.menu_idx
    }
}

#[wasm_bindgen]
pub struct KingdomsGpu {
    output: GpuCanvas,
    gpu: gpu::Gpu,
}

#[wasm_bindgen]
impl KingdomsGpu {
    pub async fn create(canvas: HtmlCanvasElement) -> Result<KingdomsGpu, JsError> {
        let output = GpuCanvas::create(canvas, SIZE).await?;
        let gpu = gpu::Gpu::new(
            &output.adapter,
            output.device.clone(),
            output.queue.clone(),
            output.format,
            &art::procedural_sprites(),
        )
        .await
        .map_err(error)?;
        Ok(Self { output, gpu })
    }

    pub async fn upload(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Result<(), JsError> {
        self.output.check()?;
        self.gpu
            .upload(TextureId(id), [width, height], &rgba)
            .await
            .map_err(error)
    }

    pub fn present(&mut self, app: &BrowserKingdoms) -> Result<bool, JsError> {
        self.output.frame(|view| {
            self.gpu
                .draw(&app.0, view, surface(1.0))
                .map(|_| ())
                .map_err(error)
        })
    }
}

#[wasm_bindgen]
pub struct KingdomsCpu {
    renderer: CpuUiRenderer,
    context: CanvasRenderingContext2d,
    pixels: Vec<u8>,
    last: Option<DrawListCacheKey>,
}

#[wasm_bindgen]
impl KingdomsCpu {
    #[wasm_bindgen(constructor)]
    pub fn new(canvas: HtmlCanvasElement, app: &BrowserKingdoms) -> Result<Self, JsError> {
        let [width, height] = CPU_SIZE;
        canvas.set_width(width);
        canvas.set_height(height);
        let context = canvas
            .get_context("2d")
            .map_err(|e| error(format!("{e:?}")))?
            .and_then(|value| value.dyn_into().ok())
            .ok_or_else(|| error("Canvas2D context unavailable"))?;
        let mut cpu = Self {
            renderer: CpuUiRenderer::default(),
            context,
            pixels: vec![0; (width * height * 4) as usize],
            last: None,
        };
        for sprite in &app.0.sprites {
            cpu.upload(sprite.id.0, sprite.size[0], sprite.size[1], &sprite.rgba)?;
        }
        Ok(cpu)
    }

    pub fn upload(&mut self, id: u32, width: u32, height: u32, rgba: &[u8]) -> Result<(), JsError> {
        let texture = CpuTexture::from_rgba8(width, height, rgba).map_err(error)?;
        self.renderer.register_texture(TextureId(id), texture);
        self.last = None;
        Ok(())
    }

    pub fn present(&mut self, app: &BrowserKingdoms) -> Result<bool, JsError> {
        let list = &app.0.list;
        let key = list.cache_key();
        if self.last == Some(key) {
            return Ok(true);
        }
        let [width, height] = CPU_SIZE;
        self.renderer
            .render(
                list,
                CpuTarget {
                    pixels: &mut self.pixels,
                    width,
                    height,
                    stride: width as usize * 4,
                    format: CpuPixelFormat::Rgba8Srgb,
                    scale_factor: CPU_SCALE,
                },
                DamageRegion::FULL,
                &app.0.text,
            )
            .map_err(error)?;
        let image =
            ImageData::new_with_u8_clamped_array_and_sh(Clamped(&self.pixels), width, height)
                .map_err(|e| error(format!("{e:?}")))?;
        self.context
            .put_image_data(&image, 0.0, 0.0)
            .map_err(|e| error(format!("{e:?}")))?;
        self.last = Some(key);
        Ok(true)
    }
}
