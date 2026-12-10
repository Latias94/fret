#[cfg(feature = "gpu")]
mod gpu;

use std::io::{self, Write};

use fret_core::text::TextLayoutCache;
use fret_cpu::{CpuFrameStats, CpuRenderError, CpuTarget, CpuUiRenderer};
use fret_render::{DamageRegion, DrawList, UiSurface};
use serde::Serialize;

use super::metrics::{WorkCounts, WorkStage};
use super::{CliResult, PIXEL_PHASE, Phase, PreviewBackend, PreviewReport, Status};

#[derive(Debug, Serialize)]
pub(super) struct CpuReport {
    pixels_touched: usize,
    commands_drawn: usize,
    unsupported_slots: usize,
    unsupported_materials: usize,
    unsupported_transforms: usize,
    unsupported_commands: usize,
    missing_textures: usize,
    missing_glyphs: usize,
}

impl From<CpuFrameStats> for CpuReport {
    fn from(stats: CpuFrameStats) -> Self {
        Self {
            pixels_touched: stats.pixels_touched,
            commands_drawn: stats.commands_drawn,
            unsupported_slots: stats.unsupported_slots,
            unsupported_materials: stats.unsupported_materials,
            unsupported_transforms: stats.unsupported_transforms,
            unsupported_commands: stats.unsupported_commands,
            missing_textures: stats.missing_textures,
            missing_glyphs: stats.missing_glyphs,
        }
    }
}

impl CpuReport {
    fn skipped(&self) -> [(&'static str, usize); 6] {
        [
            ("unsupported_slots", self.unsupported_slots),
            ("unsupported_materials", self.unsupported_materials),
            ("unsupported_transforms", self.unsupported_transforms),
            ("unsupported_commands", self.unsupported_commands),
            ("missing_textures", self.missing_textures),
            ("missing_glyphs", self.missing_glyphs),
        ]
    }

    pub(super) fn write_text(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "cpu drew {} commands and touched {} pixels",
            self.commands_drawn, self.pixels_touched
        )?;
        for (kind, count) in self.skipped().into_iter().filter(|&(_, count)| count != 0) {
            writeln!(out, "cpu {kind}={count}")?;
        }
        Ok(())
    }
}

pub(super) fn capture(
    report: &mut PreviewReport,
    surface: UiSurface,
    list: &mut DrawList,
    text: &TextLayoutCache,
    png: bool,
    settled: bool,
) -> Option<Vec<u8>> {
    let size = report.fixture.pixel_size;
    let pixels = match report.backend {
        PreviewBackend::Cpu => rasterize_cpu(report, surface, list, text).map_err(Into::into),
        PreviewBackend::Gpu => rasterize_gpu(report, surface, list, text, settled),
    };
    let result = pixels.and_then(|pixels| png.then(|| encode_png(size, &pixels)).transpose());
    match result {
        Ok(png) => {
            report.phases.pixels = Status::Passed;
            png
        }
        Err(error) => {
            report.fail(Phase::Pixels, "render", error.to_string(), None);
            None
        }
    }
}

fn rasterize_cpu(
    report: &mut PreviewReport,
    surface: UiSurface,
    list: &DrawList,
    text: &TextLayoutCache,
) -> Result<Vec<u8>, CpuRenderError> {
    let [width, height] = report.fixture.pixel_size;
    let stride = width as usize * 4;
    let mut pixels = vec![0; stride * height as usize];
    let target = CpuTarget {
        pixels: &mut pixels,
        width,
        height,
        stride,
        format: Default::default(),
        scale_factor: surface.scale_factor(),
    };
    let stats =
        CpuReport::from(CpuUiRenderer::new().render(list, target, DamageRegion::FULL, text)?);
    for (kind, count) in stats.skipped().into_iter().filter(|&(_, count)| count != 0) {
        report.limit(PIXEL_PHASE, kind, count.to_string(), None);
    }
    if let Some(metrics) = &mut report.metrics {
        metrics.push_work(
            WorkStage::Rasterize,
            WorkCounts {
                cpu_draw_commands: Some(stats.commands_drawn),
                ..WorkCounts::default()
            },
        );
    }
    report.cpu = Some(stats);
    Ok(pixels)
}

#[cfg(feature = "gpu")]
use gpu::rasterize as rasterize_gpu;

#[cfg(not(feature = "gpu"))]
fn rasterize_gpu(
    _: &mut PreviewReport,
    _: UiSurface,
    _: &mut DrawList,
    _: &TextLayoutCache,
    _: bool,
) -> CliResult<Vec<u8>> {
    Err("GPU preview requires a build of fret-cli with the gpu feature".into())
}

fn encode_png([width, height]: [u32; 2], pixels: &[u8]) -> CliResult<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(pixels)?;
    writer.finish()?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use fret_render::{Affine2d, DrawCmd, MaterialId, Rect};

    use super::*;

    #[test]
    fn cpu_evidence_counts_material_and_non_affine_commands() {
        let mut list = DrawList::new();
        let bounds = Rect::new(0.0, 0.0, 4.0, 4.0);
        list.push_material(bounds, MaterialId(43), &[], 1.0, 6);
        let mut matrix = Affine2d::IDENTITY.matrix();
        matrix[0][3] = 0.1;
        list.push_transform(matrix);
        list.push(DrawCmd::PopTransform);
        let stats = CpuUiRenderer::new()
            .render(
                &list,
                CpuTarget {
                    pixels: &mut [0; 64],
                    width: 4,
                    height: 4,
                    stride: 16,
                    format: Default::default(),
                    scale_factor: 1.0,
                },
                DamageRegion::FULL,
                &TextLayoutCache::new(),
            )
            .unwrap();
        let mut text = Vec::new();
        CpuReport::from(stats).write_text(&mut text).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert!(text.contains("cpu unsupported_materials=1"), "{text}");
        assert!(text.contains("cpu unsupported_transforms=1"), "{text}");
    }
}
