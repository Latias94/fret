//! Compile the native examples' portable modules with browser-owned resource entry points.
//! The exact substitutions keep the retained controllers and render passes in one source.

use std::{env, fs, path::Path};

fn replace(source: String, from: &str, to: &str) -> String {
    assert_eq!(source.matches(from).count(), 1, "expected one `{from}`");
    source.replace(from, to)
}

fn section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let (_, after) = source.split_once(start).expect(start);
    let (body, _) = after.split_once(end).expect(end);
    &source[source.len() - after.len() - start.len()..][..start.len() + body.len()]
}

fn remove(source: String, start: &str, end: &str) -> String {
    let part = section(&source, start, end);
    assert_eq!(source.matches(part).count(), 1);
    source.replace(part, "")
}

fn example(path: &str) -> String {
    let path = Path::new("../../crates/fret-host/examples").join(path);
    println!("cargo:rerun-if-changed={}", path.display());
    // Modules included from OUT_DIR use the original file's code and ordinary comments.
    fs::read_to_string(path)
        .expect("read native example source")
        .replace("\r\n", "\n")
        .replace("//!", "//")
}

fn game_state(
    path: &str,
    font_start: &str,
    font_end: &str,
    after_a11y: &str,
    source_from: &str,
    source_to: &str,
) -> String {
    let source = example(path);
    let source = remove(source, "const SOURCE: &str", "\n");
    let source = remove(source, font_start, font_end);
    let source = remove(source, "    pub fn accessibility_action(", after_a11y);
    let source = replace(
        source,
        "pub fn new()",
        "pub fn new(source: &str, text: TextLayoutCache)",
    );
    let source = replace(source, source_from, source_to);
    let source = replace(source, "sync::Arc, ", "");
    replace(
        source,
        "text::{Blob, TextLayoutCache}",
        "text::TextLayoutCache",
    )
}

fn phantom_gpu() -> String {
    let source = example("phantom_hud/gpu.rs");
    let source = source.replace(
        "register_external_texture(",
        "register_external_texture_async(",
    );
    let source = replace(
        source,
        "renderer.register_external_texture_async(sprite.id, texture)?;",
        "renderer.register_external_texture_async(sprite.id, texture).await?;",
    );
    let source = replace(
        source,
        "pub fn new(adapter: &wgpu::Adapter, format: wgpu::TextureFormat, hud: &Hud)",
        "pub async fn new(adapter: &wgpu::Adapter, device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat, hud: &Hud, surface: UiSurface)",
    );
    let source = replace(
        source,
        "        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;\n",
        "",
    );
    let source = replace(source, "        Ok(Self {", "        let mut gpu = Self {");
    let source = replace(
        source,
        "            attachments: None,\n        })",
        "            attachments: None,\n        };\n        gpu.prepare_arena(hud, surface).await?;\n        Ok(gpu)",
    );
    let prepare = section(
        &source,
        "        let bounds = hud",
        "        let attachments =",
    )
    .replace("            )?;", "            ).await?;");
    let source = remove(
        source,
        "        let bounds = hud",
        "        let attachments =",
    );
    let source = replace(
        source,
        "    pub fn draw(",
        &format!(
            "    async fn prepare_arena(&mut self, hud: &Hud, surface: UiSurface) -> Result<()> {{\n{prepare}        Ok(())\n    }}\n\n    pub fn draw("
        ),
    );
    let source = replace(
        source,
        "let [width, height] = size.map",
        "let [width, height] = attachments.size.map",
    );
    source
        .split_once("#[cfg(test)]")
        .expect("native GPU test")
        .0
        .into()
}

fn kingdoms_gpu() -> String {
    let source = example("three_kingdoms_menu/gpu.rs");
    let source = replace(source, "use std::path::Path;\n\n", "");
    let source = remove(
        source,
        "    /// Headless real-GPU",
        "}\n\nstruct StagePipeline",
    );
    let source = replace(
        source,
        "    pub fn new(\n        adapter: &wgpu::Adapter,",
        "    pub async fn new(\n        adapter: &wgpu::Adapter,\n        device: wgpu::Device,\n        queue: wgpu::Queue,",
    );
    let source = replace(
        source,
        "        app: &Showcase,\n    ) -> Result<Self>",
        "        sprites: &[super::art::SpriteArt],\n    ) -> Result<Self>",
    );
    let source = replace(
        source,
        "for sprite in &app.sprites",
        "for sprite in sprites",
    );
    let source = replace(
        source,
        "        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;\n",
        "",
    );
    let source = replace(
        source,
        "renderer.register_external_texture(sprite.id, texture)?;",
        "renderer.register_external_texture_async(sprite.id, texture).await?;",
    );
    replace(
        source,
        "    pub fn draw(",
        r#"    pub async fn upload(&mut self, id: fret_render::TextureId, size: [u32; 2], rgba: &[u8]) -> Result<()> {
        let texture = upload_srgb_sprite(&self.device, &self.queue, Some("Three Kingdoms sprite"), size, &[rgba], TextureSamplerDesc::LINEAR)?;
        self.renderer.register_external_texture_async(id, texture).await?;
        Ok(())
    }

    pub fn draw("#,
    )
}

fn studio_scene() -> String {
    let source = example("editor/scene.rs");
    let source = remove(source, "pub(super) const SV_MATERIAL", "const SHADER:");
    let source = replace(source, ", MaterialId, QUAD_SHADER_PRELUDE", "");
    let source = replace(
        source,
        "ExternalTextureDesc, MaterialDesc, PassTargetKey, WgpuUiRenderer",
        "ExternalTextureDesc, WgpuUiRenderer",
    );
    let source = replace(
        source,
        "pub fn new(device: &wgpu::Device, renderer: &mut WgpuUiRenderer) -> Self",
        "pub async fn new(device: &wgpu::Device, renderer: &mut WgpuUiRenderer) -> Result<Self, fret_wgpu::RenderError>",
    );
    let source = replace(
        source,
        ".register_external_texture(TEXTURE, descriptor)\n            .expect(\"register the editor scene color texture\");",
        ".register_external_texture_async(TEXTURE, descriptor).await?;",
    );
    let source = replace(
        source,
        "        Self {\n            pipeline,",
        "        Ok(Self {\n            pipeline,",
    );
    let source = replace(
        source,
        "            depth,\n        }",
        "            depth,\n        })",
    );
    replace(
        source,
        "    pub fn orbit(&mut self",
        r#"    pub fn zoom(&mut self, dy: f32) {
        self.distance = (self.distance * (dy * 0.0018).exp()).clamp(4.5, 18.0);
    }

    pub fn orbit(&mut self"#,
    )
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32") {
        return;
    }
    let out = env::var_os("OUT_DIR").expect("Cargo output directory");
    let out = Path::new(&out);

    let phantom = game_state(
        "phantom_hud/hud.rs",
        "        let mut text = TextLayoutCache::new();",
        "        let find =",
        "    pub fn set_reduced_motion",
        "\"phantom_hud\",\n            SOURCE,",
        "\"phantom_hud\",\n            source,",
    );
    let phantom = replace(
        phantom,
        "#[path = \"../support/sprite_bundle.rs\"]\nmod sprite_bundle;\nuse sprite_bundle::{SpriteBundle, encode_png};",
        "use super::sprite_bundle::{self, SpriteBundle, encode_png};",
    );
    let kingdoms = game_state(
        "three_kingdoms_menu/state.rs",
        "        // Enable system fonts",
        "        let _stage_slot",
        "    fn surface_runtime",
        "\"three_kingdoms_menu\", SOURCE,",
        "\"three_kingdoms_menu\", source,",
    );
    let kingdoms = replace(kingdoms, ", SeatId", "");
    let kingdoms = replace(
        kingdoms,
        "let art::SceneArt { sprites, pngs } = art::load_all_sprites()?;",
        "let art::SceneArt { sprites, pngs } = art::browser_scene_art()?;",
    );
    let kingdoms = kingdoms
        .split_once("#[cfg(test)]")
        .map_or(kingdoms.clone(), |(head, _)| head.to_owned());
    let art = example("three_kingdoms_menu/art.rs");
    let art = remove(art, "fn decode_png(", "fn point_in_poly(");
    let art = replace(art, "use std::io::Cursor;\n\n", "");
    let (art, _) = art
        .split_once("pub(super) fn load_all_sprites")
        .expect("native sprite loader");
    let art = format!(
        r#"{art}pub(super) fn procedural_sprites() -> Vec<SpriteArt> {{
    vec![render_gold_crown(), render_swallowtail_ribbon()]
}}

pub(super) fn browser_scene_art() -> Result<SceneArt, Box<dyn std::error::Error>> {{
    let baked = [
        TEX_ZY_F1, TEX_ZY_F2, TEX_ZY_F3, TEX_ZY_F4,
        TEX_LU_BU_ACTION, TEX_ZHUGE_ACTION, TEX_DIAOCHAN_ACTION,
        TEX_ZY_INSPECT, TEX_LU_BU_INSPECT, TEX_ZHUGE_INSPECT, TEX_DIAOCHAN_INSPECT,
        TEX_AVATAR_ZY, TEX_AVATAR_LU_BU, TEX_AVATAR_ZHUGE, TEX_AVATAR_DIAOCHAN,
        TEX_CREST_ZY, TEX_CREST_LU_BU, TEX_CREST_ZHUGE, TEX_CREST_DIAOCHAN,
        TEX_STAMP_EQUIPPED,
        TEX_FX_PIERCE, TEX_FX_FIRE, TEX_FX_THUNDER, TEX_FX_HEAL, TEX_FX_GUARD, TEX_FX_SWIFT,
    ];
    let mut pngs: Vec<(TextureId, Vec<u8>)> = Vec::with_capacity(baked.len() + 2);
    for id in baked {{
        // Distinct 1x1 pixel per TextureId avoids blake3 digest collisions in the asset table.
        let pixel = [(id.0 & 0xff) as u8, ((id.0 >> 8) & 0xff) as u8, 0, 255];
        pngs.push((id, super::sprite_bundle::encode_png([1, 1], &pixel)?));
    }}
    let sprites = procedural_sprites();
    for sprite in &sprites {{
        pngs.push((sprite.id, super::sprite_bundle::encode_png(sprite.size, &sprite.rgba)?));
    }}
    Ok(SceneArt {{ sprites, pngs }})
}}
"#
    );

    for (name, source) in [
        ("sprite_bundle.rs", example("support/sprite_bundle.rs")),
        ("phantom_hud.rs", phantom),
        ("phantom_gpu.rs", phantom_gpu()),
        ("arena.wgsl", example("phantom_hud/arena.wgsl")),
        ("kingdoms_state.rs", kingdoms),
        ("kingdoms_art.rs", art),
        ("kingdoms_gpu.rs", kingdoms_gpu()),
        ("stage.wgsl", example("three_kingdoms_menu/stage.wgsl")),
        ("studio_scene.rs", studio_scene()),
    ] {
        fs::write(out.join(name), source).expect("write browser example module");
    }
}
