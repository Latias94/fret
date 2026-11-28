//! `WgpuUiRenderer` Extract → Prepare → Render contract (`ADR-0004`).
//!
//! `P1-U4` populates the 4 built-in storage-buffer pipelines (`sdf_quad`, `sprite`, `glyph`,
//! `external_texture`) and 2D/3D depth pipeline variants behind this seam.

use bytemuck::{Pod, Zeroable};
use fret_render::{DrawCmd, DrawList, MaterialId, TextureId, UiSurface};
use rustc_hash::FxHashMap;
use thiserror::Error;

/// GPU instance payload for batched analytical SDF rounded quads (`bytemuck` POD).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Pod, Zeroable)]
pub struct QuadInstance {
    pub bounds: [f32; 4],
    pub clip_rect: [f32; 4],
    pub fill: [f32; 4],
    pub border_color: [f32; 4],
    pub corners: [f32; 4],
    pub border_width: f32,
    pub shadow_blur: f32,
    pub flags: u32,
    pub _pad: u32,
}

/// Errors emitted by [`WgpuUiRenderer`].
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("draw list contains unbalanced PushClip/PopClip or PushTransform/PopTransform")]
    UnbalancedDrawList,
    #[error("external texture {0:?} is not registered")]
    MissingTexture(TextureId),
    #[error("custom material {0:?} is not registered")]
    MissingMaterial(MaterialId),
}

/// Frame statistics captured on each [`WgpuUiRenderer::prepare`] pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub quad_instances: u32,
    pub sprite_instances: u32,
    pub glyph_instances: u32,
    pub external_textures: u32,
    pub custom_materials: u32,
    pub clip_changes: u32,
    pub draw_calls: u32,
}

/// Computes a standard top-left orthographic projection matrix for `ScreenOverlay` / `Offscreen` surfaces.
pub fn ortho_projection(width: f32, height: f32) -> [[f32; 4]; 4] {
    let w = width.max(1.0);
    let h = height.max(1.0);
    [
        [2.0 / w, 0.0, 0.0, 0.0],
        [0.0, -2.0 / h, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 1.0],
    ]
}

/// Hostless `wgpu` UI renderer.
#[derive(Debug)]
pub struct WgpuUiRenderer {
    target_format: wgpu::TextureFormat,
    external_textures: FxHashMap<TextureId, wgpu::TextureView>,
    custom_materials: FxHashMap<MaterialId, wgpu::RenderPipeline>,
    last_stats: FrameStats,
}

impl WgpuUiRenderer {
    /// Initializes renderer state against a caller-owned `wgpu::Device` and target format.
    pub fn new(_device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        Self {
            target_format,
            external_textures: FxHashMap::default(),
            custom_materials: FxHashMap::default(),
            last_stats: FrameStats::default(),
        }
    }

    pub fn target_format(&self) -> wgpu::TextureFormat {
        self.target_format
    }

    /// Registers a zero-copy external texture view (e.g., 3D scene viewport or `tex-packer` atlas).
    pub fn register_external_texture(&mut self, id: TextureId, view: wgpu::TextureView) {
        self.external_textures.insert(id, view);
    }

    pub fn unregister_external_texture(&mut self, id: TextureId) -> bool {
        self.external_textures.remove(&id).is_some()
    }

    /// Registers a custom WGSL UI material pipeline conforming to `@group(0)` + `@group(1)`.
    pub fn register_material(&mut self, id: MaterialId, pipeline: wgpu::RenderPipeline) {
        self.custom_materials.insert(id, pipeline);
    }

    pub fn unregister_material(&mut self, id: MaterialId) -> bool {
        self.custom_materials.remove(&id).is_some()
    }

    pub fn last_stats(&self) -> FrameStats {
        self.last_stats
    }

    /// **Prepare phase**: batches primitives, flushes glyph atlas uploads, and stages GPU buffers.
    pub fn prepare(
        &mut self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        draw_list: &DrawList,
        _surface: UiSurface,
    ) -> Result<FrameStats, RenderError> {
        if !draw_list.is_balanced() {
            return Err(RenderError::UnbalancedDrawList);
        }

        let mut stats = FrameStats::default();
        for cmd in &draw_list.commands {
            match cmd {
                DrawCmd::SdfQuad { .. } => stats.quad_instances += 1,
                DrawCmd::Sprite { .. } => stats.sprite_instances += 1,
                DrawCmd::GlyphRun { glyph_count, .. } => stats.glyph_instances += *glyph_count,
                DrawCmd::ExternalTexture { texture, .. } => {
                    if !self.external_textures.contains_key(texture) {
                        return Err(RenderError::MissingTexture(*texture));
                    }
                    stats.external_textures += 1;
                }
                DrawCmd::CustomMaterial { material, .. } => {
                    if !self.custom_materials.contains_key(material) {
                        return Err(RenderError::MissingMaterial(*material));
                    }
                    stats.custom_materials += 1;
                }
                DrawCmd::PushClip(_) | DrawCmd::PopClip => stats.clip_changes += 1,
                DrawCmd::PushTransform(_) | DrawCmd::PopTransform => {}
            }
        }

        self.last_stats = stats;
        Ok(stats)
    }

    /// **Render phase**: records instanced UI draw calls directly into a caller-owned `RenderPass`.
    pub fn render<'a>(
        &'a self,
        _render_pass: &mut wgpu::RenderPass<'a>,
        _view_proj: [[f32; 4]; 4],
    ) {
        // Implemented in P1-U4.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ortho_projection_maps_screen_corners_to_ndc() {
        let m = ortho_projection(800.0, 600.0);
        assert!((m[3][0] - (-1.0)).abs() < 1e-6);
        assert!((m[3][1] - 1.0).abs() < 1e-6);
        let x1 = m[0][0] * 800.0 + m[3][0];
        let y1 = m[1][1] * 600.0 + m[3][1];
        assert!((x1 - 1.0).abs() < 1e-6);
        assert!((y1 - (-1.0)).abs() < 1e-6);
    }

    #[test]
    fn quad_instance_is_pod_and_16_byte_aligned() {
        let inst = QuadInstance::default();
        let bytes = bytemuck::bytes_of(&inst);
        assert_eq!(bytes.len(), 96);
        assert_eq!(bytes.len() % 16, 0);
    }
}
