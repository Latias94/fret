//! Offscreen rendering, straight-alpha sRGB golden fixtures, and pixel comparison.

use std::{
    borrow::Cow,
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Seek, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use fret_cpu::{CpuFrameStats, CpuPixelFormat, CpuRenderError, CpuTarget, CpuUiRenderer};
#[cfg(feature = "golden")]
use fret_render::MaterialId;
use fret_render::{Color, DamageRegion, Rect};
#[cfg(feature = "golden")]
use fret_wgpu::{
    FrameStats, MaterialDesc, PassTargetKey, ReadbackError, RenderSlotCall, Rgba8Readback,
    UiPassState, WgpuUiRenderer, renderer::QUAD_SHADER_PRELUDE,
};
use thiserror::Error;
#[cfg(feature = "golden")]
pub use wgpu;

use crate::FretTester;

static ARTIFACT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
#[cfg(any(feature = "golden", test))]
const SOLID_CHANNEL_DELTA: u8 = 2;
const EDGE_GRADIENT: u8 = 4;
#[cfg(feature = "golden")]
const TARGET: PassTargetKey = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);

/// The CC0 `sRGB-v4.icc` from <https://github.com/saucecontrol/Compact-ICC-Profiles>.
const SRGB_ICC_PROFILE: &[u8] = &[
    0x00, 0x00, 0x01, 0xe0, 0x6c, 0x63, 0x6d, 0x73, 0x04, 0x20, 0x00, 0x00, 0x6d, 0x6e, 0x74, 0x72,
    0x52, 0x47, 0x42, 0x20, 0x58, 0x59, 0x5a, 0x20, 0x07, 0xe2, 0x00, 0x03, 0x00, 0x14, 0x00, 0x09,
    0x00, 0x0e, 0x00, 0x1d, 0x61, 0x63, 0x73, 0x70, 0x4d, 0x53, 0x46, 0x54, 0x00, 0x00, 0x00, 0x00,
    0x73, 0x61, 0x77, 0x73, 0x63, 0x74, 0x72, 0x6c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf6, 0xd6, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0xd3, 0x2d,
    0x68, 0x61, 0x6e, 0x64, 0x79, 0xe9, 0xbf, 0x56, 0x5a, 0x3e, 0x01, 0xb6, 0x83, 0x23, 0x85, 0x55,
    0x46, 0xf7, 0x4f, 0xaa, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x0a, 0x64, 0x65, 0x73, 0x63, 0x00, 0x00, 0x00, 0xfc, 0x00, 0x00, 0x00, 0x24,
    0x63, 0x70, 0x72, 0x74, 0x00, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x22, 0x77, 0x74, 0x70, 0x74,
    0x00, 0x00, 0x01, 0x44, 0x00, 0x00, 0x00, 0x14, 0x63, 0x68, 0x61, 0x64, 0x00, 0x00, 0x01, 0x58,
    0x00, 0x00, 0x00, 0x2c, 0x72, 0x58, 0x59, 0x5a, 0x00, 0x00, 0x01, 0x84, 0x00, 0x00, 0x00, 0x14,
    0x67, 0x58, 0x59, 0x5a, 0x00, 0x00, 0x01, 0x98, 0x00, 0x00, 0x00, 0x14, 0x62, 0x58, 0x59, 0x5a,
    0x00, 0x00, 0x01, 0xac, 0x00, 0x00, 0x00, 0x14, 0x72, 0x54, 0x52, 0x43, 0x00, 0x00, 0x01, 0xc0,
    0x00, 0x00, 0x00, 0x20, 0x67, 0x54, 0x52, 0x43, 0x00, 0x00, 0x01, 0xc0, 0x00, 0x00, 0x00, 0x20,
    0x62, 0x54, 0x52, 0x43, 0x00, 0x00, 0x01, 0xc0, 0x00, 0x00, 0x00, 0x20, 0x6d, 0x6c, 0x75, 0x63,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0c, 0x65, 0x6e, 0x55, 0x53,
    0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x1c, 0x00, 0x73, 0x00, 0x52, 0x00, 0x47, 0x00, 0x42,
    0x6d, 0x6c, 0x75, 0x63, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0c,
    0x65, 0x6e, 0x55, 0x53, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x1c, 0x00, 0x43, 0x00, 0x43,
    0x00, 0x30, 0x00, 0x00, 0x58, 0x59, 0x5a, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf6, 0xd6,
    0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0xd3, 0x2d, 0x73, 0x66, 0x33, 0x32, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x01, 0x0c, 0x3f, 0x00, 0x00, 0x05, 0xdd, 0xff, 0xff, 0xf3, 0x26, 0x00, 0x00, 0x07, 0x90,
    0x00, 0x00, 0xfd, 0x92, 0xff, 0xff, 0xfb, 0xa1, 0xff, 0xff, 0xfd, 0xa2, 0x00, 0x00, 0x03, 0xdc,
    0x00, 0x00, 0xc0, 0x71, 0x58, 0x59, 0x5a, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6f, 0xa0,
    0x00, 0x00, 0x38, 0xf2, 0x00, 0x00, 0x03, 0x8f, 0x58, 0x59, 0x5a, 0x20, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x62, 0x96, 0x00, 0x00, 0xb7, 0x89, 0x00, 0x00, 0x18, 0xda, 0x58, 0x59, 0x5a, 0x20,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0xa0, 0x00, 0x00, 0x0f, 0x85, 0x00, 0x00, 0xb6, 0xc4,
    0x70, 0x61, 0x72, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x02, 0x66, 0x69,
    0x00, 0x00, 0xf2, 0xa7, 0x00, 0x00, 0x0d, 0x59, 0x00, 0x00, 0x13, 0xd0, 0x00, 0x00, 0x0a, 0x5b,
];

fn artifact_id() -> String {
    let sequence = ARTIFACT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{}-{sequence}", process::id())
}

#[derive(Debug, Error)]
pub enum GoldenError {
    #[cfg(feature = "golden")]
    #[error(transparent)]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[cfg(feature = "golden")]
    #[error(transparent)]
    Device(#[from] wgpu::RequestDeviceError),
    #[cfg(feature = "golden")]
    #[error(transparent)]
    Prepare(#[from] fret_wgpu::RenderError),
    #[cfg(feature = "golden")]
    #[error(transparent)]
    Poll(#[from] wgpu::PollError),
    #[cfg(feature = "golden")]
    #[error(transparent)]
    Map(#[from] wgpu::BufferAsyncError),
    #[cfg(feature = "golden")]
    #[error(transparent)]
    Callback(#[from] std::sync::mpsc::RecvTimeoutError),
    #[cfg(feature = "golden")]
    #[error(transparent)]
    ReadPixels(#[from] wgpu::MapRangeError),
    #[cfg(feature = "golden")]
    #[error(transparent)]
    Readback(ReadbackError),
    #[error(transparent)]
    Cpu(#[from] CpuRenderError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Decode(#[from] png::DecodingError),
    #[error(transparent)]
    Encode(#[from] png::EncodingError),
    #[error("invalid offscreen size {0:?}")]
    Size([u32; 2]),
    #[error("viewport {logical:?} at scale {scale} has no valid pixel extent")]
    ViewportSize { logical: [f32; 2], scale: f32 },
    #[error("offscreen size {actual:?} must match the viewport pixel extent {expected:?}")]
    SizeMismatch {
        expected: [u32; 2],
        actual: [u32; 2],
    },
    #[error("the retained frame is stale; pump the tester before capturing it")]
    StalePaint,
    #[error("expected an 8-bit sRGB RGBA PNG fixture")]
    Format,
    #[error("could not load fixture {fixture:?}: {source}. See {diagnostics:?}/report.html")]
    Baseline {
        fixture: PathBuf,
        diagnostics: PathBuf,
        #[source]
        source: Box<GoldenError>,
    },
    #[error(
        "fixture {fixture:?} differs from the capture ({expected:?} vs {actual:?}, {pixels} differing or missing pixels). See {diagnostics:?}"
    )]
    Difference {
        fixture: PathBuf,
        expected: [u32; 2],
        actual: [u32; 2],
        pixels: usize,
        diagnostics: PathBuf,
    },
}

#[cfg(feature = "golden")]
impl From<ReadbackError> for GoldenError {
    fn from(error: ReadbackError) -> Self {
        match error {
            ReadbackError::Size(size) => Self::Size(size),
            ReadbackError::Poll(error) => Self::Poll(error),
            ReadbackError::Map(error) => Self::Map(error),
            ReadbackError::Callback(error) => Self::Callback(error),
            ReadbackError::ReadPixels(error) => Self::ReadPixels(error),
            error => Self::Readback(error),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GoldenTolerance {
    /// A pixel differs if any of its four channels exceeds this byte delta.
    pub max_channel_delta: u8,
    pub max_differing_pixels: usize,
}

#[derive(Clone, Copy)]
enum PixelBudget {
    Uniform(GoldenTolerance),
    #[cfg(any(feature = "golden", test))]
    Parity(GoldenTolerance),
}

#[derive(Debug, PartialEq, Eq)]
pub struct RgbaImage {
    size: [u32; 2],
    bytes: Vec<u8>,
}

impl RgbaImage {
    /// Builds an expected image from straight-alpha RGBA8 sRGB bytes in top-to-bottom row order.
    pub fn from_rgba8(size: [u32; 2], bytes: Vec<u8>) -> Result<Self, GoldenError> {
        if image_len(size)? != bytes.len() {
            return Err(GoldenError::Size(size));
        }
        Ok(Self { size, bytes })
    }

    #[cfg(feature = "golden")]
    fn from_premultiplied_srgb(size: [u32; 2], mut bytes: Vec<u8>) -> Self {
        for pixel in bytes.as_chunks_mut::<4>().0 {
            let [r, g, b, a] = *pixel;
            match a {
                0 => *pixel = [0; 4],
                255 => {}
                alpha => {
                    let [red, green, blue, opacity] = Color::from_srgb8(r, g, b, alpha).to_array();
                    // RGB and alpha round independently. Preserve white at the low end of the alpha bin.
                    let white_floor = encode_srgb8((f32::from(alpha) - 0.5) / 255.0);
                    for (channel, linear) in pixel[..3].iter_mut().zip([red, green, blue]) {
                        *channel = if *channel >= white_floor {
                            255
                        } else {
                            encode_srgb8(linear / opacity)
                        };
                    }
                }
            }
        }
        Self { size, bytes }
    }

    pub fn size(&self) -> [u32; 2] {
        self.size
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reads the stored sRGB RGBA bytes at an integer physical pixel coordinate.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let [width, height] = self.size;
        if x >= width || y >= height {
            return None;
        }
        let start = (y as usize * width as usize + x as usize) * 4;
        self.bytes.get(start..start + 4)?.try_into().ok()
    }

    /// Returns the tight bounds of pixels whose RGBA differs from `background` by more
    /// than `tolerance` in any channel. Both rectangles use physical pixel coordinates.
    /// Only pixels with centers inside the half-open search rectangle are considered.
    pub fn ink_bounds(&self, rect: Rect, background: [u8; 4], tolerance: u8) -> Option<Rect> {
        let [width, height] = self.size;
        let rect = rect.intersection(Rect::new(0.0, 0.0, width as f32, height as f32))?;
        let edge = |value: f32| (value - 0.5).ceil() as u32;
        let mut min = [width, height];
        let mut max = [0, 0];
        for y in edge(rect.y)..edge(rect.y + rect.height) {
            for x in edge(rect.x)..edge(rect.x + rect.width) {
                let pixel = self.pixel(x, y)?;
                if pixel
                    .into_iter()
                    .zip(background)
                    .any(|(a, b)| a.abs_diff(b) > tolerance)
                {
                    min = [min[0].min(x), min[1].min(y)];
                    max = [max[0].max(x + 1), max[1].max(y + 1)];
                }
            }
        }
        (min[0] < max[0] && min[1] < max[1]).then(|| {
            Rect::new(
                min[0] as f32,
                min[1] as f32,
                (max[0] - min[0]) as f32,
                (max[1] - min[1]) as f32,
            )
        })
    }

    /// Reads an RGBA8 PNG tagged with Fret's sRGB profile or an explicit sRGB chunk.
    pub fn read_png(path: &Path) -> Result<Self, GoldenError> {
        Self::decode_png(BufReader::new(File::open(path)?))
    }

    /// Writes this image as an sRGB-tagged RGBA8 PNG to `path`, creating parent directories.
    pub fn save_png(&self, path: &Path) -> Result<(), GoldenError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.write_png(File::create(path)?)
    }

    fn decode_png(source: impl BufRead + Seek) -> Result<Self, GoldenError> {
        let mut reader = png::Decoder::new(source).read_info()?;
        let info = reader.info();
        let is_srgb = match info.icc_profile.as_deref() {
            Some(profile) => profile == SRGB_ICC_PROFILE,
            None => info.srgb.is_some(),
        };
        if !is_srgb
            || (info.color_type, info.bit_depth) != (png::ColorType::Rgba, png::BitDepth::Eight)
        {
            return Err(GoldenError::Format);
        }
        let mut bytes = vec![0; reader.output_buffer_size().ok_or(GoldenError::Format)?];
        let info = reader.next_frame(&mut bytes)?;
        bytes.truncate(info.buffer_size());
        Ok(Self {
            size: [info.width, info.height],
            bytes,
        })
    }

    fn write_png(&self, output: impl Write) -> Result<(), GoldenError> {
        let [width, height] = self.size;
        let mut info = png::Info::with_size(width, height);
        info.color_type = png::ColorType::Rgba;
        info.bit_depth = png::BitDepth::Eight;
        info.icc_profile = Some(Cow::Borrowed(SRGB_ICC_PROFILE));
        let mut writer = png::Encoder::with_info(BufWriter::new(output), info)?.write_header()?;
        writer.write_image_data(&self.bytes)?;
        writer.finish()?;
        Ok(())
    }
}

#[cfg(feature = "golden")]
fn encode_srgb8(linear: f32) -> u8 {
    let encoded = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

fn image_len([width, height]: [u32; 2]) -> Result<usize, GoldenError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|&len| len > 0 && len <= isize::MAX as usize)
        .ok_or(GoldenError::Size([width, height]))
}

fn capture_viewport(tester: &FretTester) -> Result<([f32; 2], [u32; 2]), GoldenError> {
    if tester.needs_paint() {
        return Err(GoldenError::StalePaint);
    }
    let logical = tester.viewport.size;
    let scale = tester.scale_factor();
    let pixels = logical.map(|extent| (f64::from(extent) * f64::from(scale)).round());
    if !pixels
        .into_iter()
        .all(|extent| (1.0..=f64::from(u32::MAX)).contains(&extent))
    {
        return Err(GoldenError::ViewportSize { logical, scale });
    }
    Ok((logical, pixels.map(|extent| extent as u32)))
}

#[derive(Debug)]
pub struct CpuCapture {
    pub image: RgbaImage,
    pub stats: CpuFrameStats,
}

impl CpuCapture {
    /// Matches a fixture with zero tolerance on every channel of every pixel.
    pub fn assert_golden(&self, path: &Path) -> Result<(), GoldenError> {
        match_fixture(path, &self.image, GoldenTolerance::default(), "fret-cpu")
    }
}

/// Single-threaded software capture. No adapter or system fonts are required.
#[derive(Debug)]
pub struct CpuGoldenRenderer(CpuUiRenderer);

impl Default for CpuGoldenRenderer {
    fn default() -> Self {
        let mut renderer = CpuUiRenderer::new();
        renderer.set_threads(1);
        renderer.set_glyph_presentation(
            fret_render::glyph::GammaParams::from_gamma_and_contrast(1.8, 1.0),
            fret_render::glyph::DEFAULT_GLYPH_DISPLAY_TRANSFER,
        );
        Self(renderer)
    }
}

impl CpuGoldenRenderer {
    /// Exposes texture registration and other software renderer settings for fixtures.
    pub fn renderer_mut(&mut self) -> &mut CpuUiRenderer {
        &mut self.0
    }

    /// Uploads tightly packed straight sRGB RGBA8 texels and registers them under `id`.
    pub fn register_rgba8_texture(
        &mut self,
        id: fret_render::TextureId,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) {
        self.0.register_texture(
            id,
            fret_cpu::CpuTexture::from_rgba8(width, height, pixels)
                .expect("register rgba8 cpu golden texture"),
        );
    }

    /// Captures at the tester's logical viewport and DPI using a full redraw.
    pub fn capture(&mut self, tester: &FretTester) -> Result<CpuCapture, GoldenError> {
        let (_, size @ [width, height]) = capture_viewport(tester)?;
        let mut image = RgbaImage {
            size,
            bytes: vec![0; image_len([width, height])?],
        };
        let stats = self.redraw(tester, &mut image, DamageRegion::FULL)?;
        Ok(CpuCapture { image, stats })
    }

    /// Replays damage into an image previously captured for the same viewport and scale.
    pub fn redraw(
        &mut self,
        tester: &FretTester,
        image: &mut RgbaImage,
        damage: DamageRegion,
    ) -> Result<CpuFrameStats, GoldenError> {
        let (_, size @ [width, height]) = capture_viewport(tester)?;
        if image.size != size {
            return Err(GoldenError::SizeMismatch {
                expected: size,
                actual: image.size,
            });
        }
        let stats = self.0.render(
            tester.draw_list(),
            CpuTarget {
                pixels: &mut image.bytes,
                width,
                height,
                stride: width as usize * 4,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: tester.scale_factor(),
            },
            damage,
            &tester.text,
        )?;
        Ok(stats)
    }
}

/// WCAG 2.1 contrast between two sRGB colors. Sample pixels after compositing over
/// their intended backgrounds. Alpha is ignored in the relative luminance calculation.
pub fn contrast_ratio(a: [u8; 4], b: [u8; 4]) -> f32 {
    let luminance = |[r, g, b, a]: [u8; 4]| {
        let color = Color::from_srgb8(r, g, b, a);
        0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(feature = "golden")]
#[derive(Debug)]
pub struct Capture {
    pub image: RgbaImage,
    pub stats: FrameStats,
    logical_size: [f32; 2],
    pub adapter: wgpu::AdapterInfo,
}

#[cfg(feature = "golden")]
impl Capture {
    pub fn assert_golden(
        &self,
        path: &Path,
        tolerance: GoldenTolerance,
    ) -> Result<(), GoldenError> {
        match_fixture(path, &self.image, tolerance, &self.metadata())
    }

    /// Compares both renderers' sRGB bytes. Only edge pixels use the supplied outlier
    /// budget. Flat pixels must all meet a channel delta of at most two bytes.
    /// Both captures use straight alpha. Pixels from a translucent GPU target may lose
    /// precision when recovering straight RGB from the quantized attachment.
    pub fn assert_cpu_parity(
        &self,
        scene: &str,
        cpu: &CpuCapture,
        tolerance: GoldenTolerance,
    ) -> Result<(), GoldenError> {
        let metadata = self.metadata();
        let flat_delta = tolerance.max_channel_delta.min(SOLID_CHANNEL_DELTA);
        eprintln!("{scene} | {metadata} | edge {tolerance:?} | flat delta ≤ {flat_delta}");
        compare_golden(
            Path::new(scene),
            &cpu.image,
            &self.image,
            PixelBudget::Parity(tolerance),
            &metadata,
            None,
        )
    }

    /// Compares a generated GPU reference against the complete capture.
    pub fn assert_pixels(
        &self,
        scene: &str,
        expected: &RgbaImage,
        tolerance: GoldenTolerance,
    ) -> Result<(), GoldenError> {
        let metadata = self.metadata();
        eprintln!("{scene} | {metadata} | {tolerance:?}");
        compare_golden(
            Path::new(scene),
            expected,
            &self.image,
            PixelBudget::Uniform(tolerance),
            &metadata,
            None,
        )
    }

    /// Checks physical pixels against analytical references. The report overlays the
    /// expected probe values on the full capture so surrounding geometry stays visible.
    pub fn assert_probes(
        &self,
        scene: &str,
        probes: &[([u32; 2], [u8; 4])],
        tolerance: GoldenTolerance,
    ) -> Result<(), GoldenError> {
        let mut expected = RgbaImage {
            size: self.image.size,
            bytes: self.image.bytes.clone(),
        };
        for &([col, row], rgba) in probes {
            self.image
                .pixel(col, row)
                .ok_or(GoldenError::Size(self.image.size))?;
            let offset = (row as usize * expected.size[0] as usize + col as usize) * 4;
            expected.bytes[offset..offset + 4].copy_from_slice(&rgba);
        }
        self.assert_pixels(scene, &expected, tolerance)
    }

    fn metadata(&self) -> String {
        let adapter = &self.adapter;
        format!(
            "wgpu {:?} | {} ({:?})",
            adapter.backend, adapter.name, adapter.device_type
        )
    }

    /// Reads the pixel containing a point inside the captured logical viewport.
    pub fn pixel_at_logical(&self, point: [f32; 2]) -> Option<[u8; 4]> {
        pixel_at_logical(&self.image, self.logical_size, point)
    }
}

#[cfg(any(feature = "golden", test))]
fn pixel_at_logical(image: &RgbaImage, logical_size: [f32; 2], point: [f32; 2]) -> Option<[u8; 4]> {
    let coordinate = |axis: usize| {
        let extent = logical_size[axis];
        let pixels = image.size[axis];
        if pixels == 0 || !extent.is_finite() || !(0.0..extent).contains(&point[axis]) {
            return None;
        }
        let scale = pixels as f32 / extent;
        Some(((point[axis] * scale) as u32).min(pixels - 1))
    };
    image.pixel(coordinate(0)?, coordinate(1)?)
}

/// Reuses a device, renderer, and prepared pass state across fixture captures.
#[cfg(feature = "golden")]
#[derive(Debug)]
pub struct GoldenRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    state: UiPassState,
    adapter: wgpu::AdapterInfo,
}

#[cfg(feature = "golden")]
impl GoldenRenderer {
    pub fn new() -> Result<Self, GoldenError> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let mut renderer = WgpuUiRenderer::new(&device, &adapter)?;
        renderer.set_gamma(fret_render::glyph::GammaParams::from_gamma_and_contrast(
            1.8, 1.0,
        ));
        let mut state = renderer.create_pass_state();
        state.set_glyph_display_transfer(fret_render::ColorTransfer::Srgb);
        Ok(Self {
            device,
            queue,
            renderer,
            state,
            adapter: adapter.get_info(),
        })
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Uploads tightly packed straight sRGB RGBA8 texels and registers them under `id`.
    pub fn register_rgba8_texture(
        &mut self,
        id: fret_render::TextureId,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fret-test rgba8 texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.renderer
            .register_external_texture(
                id,
                fret_wgpu::ExternalTextureDesc::from_texture(
                    texture,
                    fret_render::ColorTransfer::Linear,
                    fret_render::AlphaMode::Straight,
                    fret_wgpu::TextureSamplerDesc::LINEAR,
                ),
            )
            .expect("register rgba8 golden texture");
    }

    /// Registers a shader-clipped, nonbatchable triangle-list custom material with premultiplied
    /// alpha blending and optional extra bind group layouts (groups 1..=3).
    pub fn register_vertex_pulled_material(
        &mut self,
        name: &str,
        shader: &str,
        fragment_entry: &str,
        extra_layouts: [Option<&wgpu::BindGroupLayout>; 3],
    ) -> MaterialId {
        let mut layouts: Vec<Option<&wgpu::BindGroupLayout>> =
            vec![Some(self.renderer.material_layout())];
        let trailing_non_empty = extra_layouts
            .iter()
            .rposition(|layout| layout.is_some())
            .map_or(0, |index| index + 1);
        layouts.extend_from_slice(&extra_layouts[..trailing_non_empty]);
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(name),
                bind_group_layouts: &layouts,
                immediate_size: 0,
            });
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{shader}").into()),
            });
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fragment_entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TARGET.color_format(),
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
        self.renderer.register_material(
            name,
            MaterialDesc {
                target: TARGET,
                pipeline,
                shader_clipped: true,
                batchable: false,
                extra_layouts,
            },
        )
    }

    pub fn set_material_bind_group(
        &mut self,
        material: MaterialId,
        group_index: u32,
        group: wgpu::BindGroup,
    ) -> bool {
        self.renderer
            .set_material_bind_group(material, TARGET, group_index, group)
    }

    /// Captures a raw `DrawList` on the offscreen GPU target without mounting a `UiTree`.
    pub fn capture_draw_list(
        &mut self,
        list: &fret_render::DrawList,
        size: [u32; 2],
        scale: f32,
    ) -> Result<Capture, GoldenError> {
        let [width, height] = size;
        let readback = Rgba8Readback::new(size, &self.device.limits())?;
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret draw-list golden target"),
            size: readback.extent(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET.color_format(),
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let surface = fret_render::UiSurface::ScreenOverlay {
            width: width as f32,
            height: height as f32,
            scale_factor: scale,
        };
        let stats = self
            .renderer
            .prepare(&mut self.state, &self.queue, list, TARGET, surface)?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.renderer.prepare_layers(
            &mut self.state,
            &mut encoder,
            [width, height],
            fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )?;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer.render_screen(
                &self.state,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, [width, height]),
            )?;
        }
        let bytes = readback.read(&self.device, &self.queue, encoder, &target)?;
        Ok(Capture {
            image: RgbaImage::from_premultiplied_srgb(size, bytes),
            stats,
            logical_size: [width as f32 / scale, height as f32 / scale],
            adapter: self.adapter.clone(),
        })
    }

    /// Registers a shader-clipped quad with premultiplied alpha for offscreen capture.
    /// The shader defines `vs_main` and `fs_main` using Fret's quad prelude.
    pub fn register_quad_material(&mut self, name: &str, shader: &str) -> MaterialId {
        let frame = self.renderer.material_layout();
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(name),
                bind_group_layouts: &[Some(frame)],
                immediate_size: 0,
            });
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{shader}").into()),
            });
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TARGET.color_format(),
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
        self.renderer.register_material(
            name,
            MaterialDesc {
                target: TARGET,
                pipeline,
                shader_clipped: true,
                batchable: true,
                extra_layouts: [None; 3],
            },
        )
    }

    /// Captures the tester's presented surface at `round(logical viewport × scale)`.
    pub fn capture(&mut self, tester: &FretTester, size: [u32; 2]) -> Result<Capture, GoldenError> {
        self.capture_with_slots(tester, size, |_, _| {})
    }

    /// Captures Fret and caller commands interleaved in the same render pass.
    pub fn capture_with_slots(
        &mut self,
        tester: &FretTester,
        size: [u32; 2],
        slots: impl FnMut(RenderSlotCall, &mut wgpu::RenderPass<'_>),
    ) -> Result<Capture, GoldenError> {
        let [width, height] = size;
        let readback = Rgba8Readback::new(size, &self.device.limits())?;
        let (logical, expected) = capture_viewport(tester)?;
        if size != expected {
            return Err(GoldenError::SizeMismatch {
                expected,
                actual: size,
            });
        }
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret golden target"),
            size: readback.extent(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET.color_format(),
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let stats = self.renderer.prepare_with_resolver(
            &mut self.state,
            &self.queue,
            tester.draw_list(),
            TARGET,
            tester.surface(),
            &tester.text,
        )?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.renderer.prepare_layers(
            &mut self.state,
            &mut encoder,
            [width, height],
            fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )?;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer.render_screen_with_slots(
                &self.state,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, [width, height]),
                slots,
            )?;
        }
        let bytes = readback.read(&self.device, &self.queue, encoder, &target)?;
        Ok(Capture {
            image: RgbaImage::from_premultiplied_srgb(size, bytes),
            stats,
            logical_size: logical,
            adapter: self.adapter.clone(),
        })
    }
}

/// Checks a PNG fixture. `FRET_UPDATE_GOLDENS=1` atomically replaces the PNG.
pub fn match_golden(
    path: &Path,
    actual: &RgbaImage,
    tolerance: GoldenTolerance,
) -> Result<(), GoldenError> {
    match_fixture(path, actual, tolerance, "RGBA8 sRGB")
}

fn match_fixture(
    path: &Path,
    actual: &RgbaImage,
    tolerance: GoldenTolerance,
    metadata: &str,
) -> Result<(), GoldenError> {
    eprintln!("{} | {metadata} | {tolerance:?}", path.display());
    if env::var_os("FRET_UPDATE_GOLDENS").as_deref() == Some(OsStr::new("1")) {
        replace_fixture(path, actual)
    } else {
        compare_fixture(path, actual, tolerance, metadata, None)
    }
}

fn compare_fixture(
    path: &Path,
    actual: &RgbaImage,
    tolerance: GoldenTolerance,
    metadata: &str,
    artifact_root: Option<&Path>,
) -> Result<(), GoldenError> {
    let expected = match RgbaImage::read_png(path) {
        Ok(expected) => expected,
        Err(source) => {
            let diagnostics = write_artifacts(
                path,
                &format!("{metadata} | Could not load baseline. {source}"),
                &[("Actual", "actual.png", actual)],
                artifact_root,
            )?;
            return Err(GoldenError::Baseline {
                fixture: path.into(),
                diagnostics,
                source: Box::new(source),
            });
        }
    };
    compare_golden(
        path,
        &expected,
        actual,
        PixelBudget::Uniform(tolerance),
        metadata,
        artifact_root,
    )
}

fn replace_fixture(path: &Path, image: &RgbaImage) -> Result<(), GoldenError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let (draft, output) = loop {
        let draft = path.with_extension(format!("{}.tmp", artifact_id()));
        match File::create_new(&draft) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            result => break (draft, result?),
        }
    };
    let result = image
        .write_png(output)
        .and_then(|()| Ok(fs::rename(&draft, path)?));
    if result.is_err() {
        let _ = fs::remove_file(draft);
    }
    result
}

fn compare_golden(
    path: &Path,
    expected: &RgbaImage,
    actual: &RgbaImage,
    budget: PixelBudget,
    metadata: &str,
    artifact_root: Option<&Path>,
) -> Result<(), GoldenError> {
    let (tolerance, solid_delta) = match budget {
        PixelBudget::Uniform(tolerance) => (tolerance, None),
        #[cfg(any(feature = "golden", test))]
        PixelBudget::Parity(tolerance) => (
            tolerance,
            Some(tolerance.max_channel_delta.min(SOLID_CHANNEL_DELTA)),
        ),
    };
    let overlap = [
        expected.size[0].min(actual.size[0]),
        expected.size[1].min(actual.size[1]),
    ];
    let area = |[width, height]: [u32; 2]| width as usize * height as usize;
    let mut pixels = area(expected.size) - area(overlap) + (area(actual.size) - area(overlap));
    let mut solid_outliers = 0;
    let expected_rows = expected
        .bytes
        .as_chunks::<4>()
        .0
        .chunks_exact(expected.size[0] as usize);
    let actual_rows = actual
        .bytes
        .as_chunks::<4>()
        .0
        .chunks_exact(actual.size[0] as usize);
    for (y, (a, b)) in expected_rows.zip(actual_rows).enumerate() {
        for (x, (a, b)) in a.iter().zip(b).enumerate() {
            let delta = channel_delta(a, b);
            let point = [x as u32, y as u32];
            if solid_delta.is_some_and(|limit| delta > limit)
                && !has_local_gradient(expected, point, a)
                && !has_local_gradient(actual, point, b)
            {
                solid_outliers += 1;
                pixels += 1;
            } else if delta > tolerance.max_channel_delta {
                pixels += 1;
            }
        }
    }
    if expected.size == actual.size
        && solid_outliers == 0
        && pixels <= tolerance.max_differing_pixels
    {
        return Ok(());
    }
    let size = [
        expected.size[0].max(actual.size[0]),
        expected.size[1].max(actual.size[1]),
    ];
    let mut diff = RgbaImage {
        size,
        bytes: Vec::with_capacity(image_len(size)?),
    };
    for row in 0..size[1] {
        for column in 0..size[0] {
            let pixel = match (expected.pixel(column, row), actual.pixel(column, row)) {
                (Some(expected), Some(actual)) => {
                    let [red, green, blue, alpha] = std::array::from_fn(|channel| {
                        expected[channel]
                            .abs_diff(actual[channel])
                            .saturating_mul(4)
                    });
                    [red.max(alpha), green.max(alpha), blue.max(alpha), 255]
                }
                (None, None) => [0, 0, 0, 255],
                _ => [255, 0, 255, 255],
            };
            diff.bytes.extend(pixel);
        }
    }
    let mut summary = format!(
        "{metadata} | {pixels} differing or missing pixels | channel delta ≤ {} | pixel budget {}",
        tolerance.max_channel_delta, tolerance.max_differing_pixels,
    );
    if let Some(limit) = solid_delta {
        summary.push_str(&format!(
            " (edges only) | {solid_outliers} solid interior outliers | solid channel delta ≤ {limit} | edge gradient > {EDGE_GRADIENT}"
        ));
    }
    let diagnostics = write_artifacts(
        path,
        &summary,
        &[
            ("Expected", "expected.png", expected),
            ("Actual", "actual.png", actual),
            ("Diff (4×)", "diff.png", &diff),
        ],
        artifact_root,
    )?;
    Err(GoldenError::Difference {
        fixture: path.into(),
        expected: expected.size,
        actual: actual.size,
        pixels,
        diagnostics,
    })
}

fn channel_delta(a: &[u8; 4], b: &[u8; 4]) -> u8 {
    a.iter()
        .zip(b)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0)
}

fn has_local_gradient(image: &RgbaImage, [x, y]: [u32; 2], pixel: &[u8; 4]) -> bool {
    [
        (x.checked_sub(1), Some(y)),
        (Some(x + 1), Some(y)),
        (Some(x), y.checked_sub(1)),
        (Some(x), Some(y + 1)),
    ]
    .into_iter()
    .filter_map(|(x, y)| image.pixel(x?, y?))
    .any(|neighbor| channel_delta(pixel, &neighbor) > EDGE_GRADIENT)
}

fn write_artifacts(
    path: &Path,
    summary: &str,
    images: &[(&str, &str, &RgbaImage)],
    artifact_root: Option<&Path>,
) -> Result<PathBuf, GoldenError> {
    let artifact_root = artifact_root.map(Path::to_path_buf).unwrap_or_else(|| {
        env::var_os("FRET_GOLDEN_ARTIFACT_DIR").map_or_else(env::temp_dir, PathBuf::from)
    });
    fs::create_dir_all(&artifact_root)?;
    let diagnostics = loop {
        let dir = artifact_root.join(format!("fret-test-{}", artifact_id()));
        match fs::create_dir(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            result => {
                result?;
                break dir;
            }
        }
    };
    let mut report = BufWriter::new(File::create(diagnostics.join("report.html"))?);
    writeln!(
        report,
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Fret golden comparison</title><style>body{{font:1rem system-ui;background:#18181b;color:#fafafa}}main{{display:flex;overflow:auto}}img{{image-rendering:pixelated;background:#36363a}}</style><h1>{}</h1><p>{}</p><main>",
        escape_html(&path.to_string_lossy()),
        escape_html(summary),
    )?;
    for &(label, filename, image) in images {
        let mut png = Vec::new();
        image.write_png(&mut png)?;
        fs::write(diagnostics.join(filename), &png)?;
        writeln!(
            report,
            "<figure><figcaption>{label} | {}×{}</figcaption><img alt=\"{label}\" src=\"data:image/png;base64,{}\"></figure>",
            image.size[0],
            image.size[1],
            STANDARD.encode(png)
        )?;
    }
    writeln!(report, "</main></html>")?;
    report.flush()?;
    Ok(diagnostics)
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[cfg(feature = "golden")]
    #[test]
    fn gpu_readback_unpremultiplies_in_linear_light_and_preserves_alpha_endpoints() {
        let image = RgbaImage::from_premultiplied_srgb(
            [4, 1],
            [
                [1, 99, 137, 128],
                [237, 137, 1, 217],
                [1, 99, 137, 255],
                [1, 2, 3, 0],
            ]
            .concat(),
        );
        assert_eq!(image.pixel(0, 0), Some([2, 137, 187, 128]));
        assert_eq!(image.pixel(1, 0), Some([255, 148, 1, 217]));
        assert_eq!(image.pixel(2, 0), Some([1, 99, 137, 255]));
        assert_eq!(image.pixel(3, 0), Some([0; 4]));
    }

    #[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
    #[test]
    fn transparent_canvas_capture_matches_straight_alpha_cpu_pixels() {
        let source = r#"@fret(1)

export component Scene() {
    row(w: 24px, h: 8px) {
        frame(w: 8px, h: 8px, bg: #fff, opacity: 0.85)
        frame(w: 8px, h: 8px, bg: #0f0)
    }
}
"#;
        let mut ui = FretTester::mount(
            fret_data::parse_blueprint(source).unwrap(),
            "Scene",
            (24.0, 8.0),
            &[],
        )
        .unwrap();
        ui.pump(std::time::Duration::ZERO).unwrap();

        let cpu = CpuGoldenRenderer::default().capture(&ui).unwrap().image;
        assert_eq!(cpu.pixel(4, 4), Some([255, 255, 255, 217]));
        assert_eq!(cpu.pixel(12, 4), Some([0, 255, 0, 255]));
        assert_eq!(cpu.pixel(20, 4), Some([0, 0, 0, 0]));

        let mut gpu = GoldenRenderer::new().unwrap();
        let mounted = gpu.capture(&ui, cpu.size()).unwrap().image;
        assert_eq!(mounted.pixel(4, 4), cpu.pixel(4, 4));
        assert_eq!(mounted, cpu);
        let raw = gpu
            .capture_draw_list(ui.draw_list(), cpu.size(), 1.0)
            .unwrap();
        assert_eq!(raw.image, cpu);
    }

    #[test]
    fn pixel_probes_respect_scale_clipping_and_channel_tolerance() {
        let background = [80, 80, 80, 255];
        let mut pixels = [background; 12];
        pixels[5] = [80, 80, 86, 255];
        pixels[6] = [80, 80, 80, 249];
        pixels[11] = [80, 80, 84, 255];
        let image = RgbaImage {
            size: [4, 3],
            bytes: pixels.into_iter().flatten().collect(),
        };
        assert_eq!(
            image.ink_bounds(Rect::new(-1.0, 0.0, 6.0, 4.0), background, 4),
            Some(Rect::new(1.0, 1.0, 2.0, 1.0))
        );
        assert_eq!(
            image.ink_bounds(Rect::new(1.6, 1.0, 0.8, 1.0), background, 0),
            None
        );
        assert_eq!(
            image.ink_bounds(Rect::new(0.0, 0.0, 4.0, 3.0), background, 6),
            None
        );
        let pixel = |point| pixel_at_logical(&image, [2.0, 1.5], point);
        assert_eq!(pixel([0.75, 0.75]), Some(pixels[5]));
        assert_eq!(pixel([-0.1, 0.0]), None);
        assert_eq!(pixel([2.0, 0.0]), None);
        assert_eq!(pixel([f32::NAN, 0.0]), None);
    }

    #[test]
    fn fractional_dpi_uses_each_actual_pixel_extent() {
        let size = [126, 128]; // 101 × 102 logical pixels at 1.25×, rounded per axis.
        let mut bytes = vec![0; (size[0] * size[1] * 4) as usize];
        let last_pixel = [20, 40, 60, 255];
        bytes
            .last_chunk_mut::<4>()
            .unwrap()
            .copy_from_slice(&last_pixel);
        let image = RgbaImage { size, bytes };
        let pixel = |point| pixel_at_logical(&image, [101.0, 102.0], point);
        assert_eq!(pixel([100.9, 101.9]), Some(last_pixel));
        assert_eq!(pixel([101.0, 101.9]), None);
        assert_eq!(pixel([100.9, 102.0]), None);
    }

    #[test]
    fn contrast_uses_decoded_srgb_luminance() {
        let white = [255; 4];
        assert!((contrast_ratio(white, [0, 0, 0, 255]) - 21.0).abs() < 0.001);
        assert!((contrast_ratio([136, 136, 136, 255], white) - 3.5449).abs() < 0.001);
        assert_eq!(contrast_ratio(white, white), 1.0);
    }

    #[test]
    fn encodes_an_icc_profile_and_accepts_legacy_srgb_fixtures() {
        let image = RgbaImage {
            size: [1, 1],
            bytes: vec![10, 20, 30, 127],
        };
        let mut encoded = Vec::new();
        image.write_png(&mut encoded).unwrap();
        let reader = png::Decoder::new(Cursor::new(&encoded))
            .read_info()
            .unwrap();
        assert_eq!(reader.info().icc_profile.as_deref(), Some(SRGB_ICC_PROFILE));
        assert!(reader.info().srgb.is_none());
        assert_eq!(RgbaImage::decode_png(Cursor::new(&encoded)).unwrap(), image);

        let mut legacy = Vec::new();
        let mut encoder = png::Encoder::new(&mut legacy, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_source_srgb(png::SrgbRenderingIntent::RelativeColorimetric);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&image.bytes).unwrap();
        writer.finish().unwrap();
        assert_eq!(RgbaImage::decode_png(Cursor::new(&legacy)).unwrap(), image);
    }

    #[test]
    fn unavailable_baselines_keep_the_actual_image_and_error_report() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("baseline&.png");
        let image = RgbaImage::from_rgba8([1, 1], vec![10, 20, 30, 255]).unwrap();
        for corrupt in [false, true] {
            if corrupt {
                fs::write(&fixture, b"invalid PNG").unwrap();
            }
            let error = compare_fixture(
                &fixture,
                &image,
                GoldenTolerance::default(),
                "CPU test",
                Some(dir.path()),
            )
            .unwrap_err();
            assert!(error.to_string().contains("report.html"));
            let GoldenError::Baseline {
                fixture: reported,
                diagnostics,
                source,
            } = error
            else {
                panic!("expected a baseline error, got {error}");
            };
            assert_eq!(reported, fixture);
            if corrupt {
                assert!(matches!(*source, GoldenError::Decode(_)));
            } else {
                assert!(
                    matches!(*source, GoldenError::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
                );
            }
            let actual = diagnostics.join("actual.png");
            assert_eq!(RgbaImage::read_png(&actual).unwrap(), image);
            let report = fs::read_to_string(diagnostics.join("report.html")).unwrap();
            assert!(report.contains("baseline&amp;.png"));
            assert!(report.contains("Could not load baseline"));
            assert!(report.contains(&STANDARD.encode(fs::read(actual).unwrap())));
            assert!(!diagnostics.join("diff.png").exists());
        }
    }

    #[test]
    fn parity_rejects_a_solid_wrong_color_block_within_the_edge_budget() {
        let dir = tempfile::tempdir().unwrap();
        let background = [80, 80, 80, 255];
        let mut pixels = [background; 20 * 20];
        let expected = RgbaImage::from_rgba8([20, 20], pixels.concat()).unwrap();
        for row in &mut pixels.as_chunks_mut::<20>().0[5..15] {
            row[5..15].fill([110, 80, 80, 255]);
        }
        let actual = RgbaImage::from_rgba8([20, 20], pixels.concat()).unwrap();
        let GoldenError::Difference {
            pixels,
            diagnostics,
            ..
        } = compare_golden(
            Path::new("solid-block"),
            &expected,
            &actual,
            PixelBudget::Parity(GoldenTolerance {
                max_channel_delta: 4,
                max_differing_pixels: 140,
            }),
            "CPU/GPU parity",
            Some(dir.path()),
        )
        .unwrap_err()
        else {
            panic!("expected a solid interior difference");
        };
        assert_eq!(pixels, 100);
        let report = fs::read_to_string(diagnostics.join("report.html")).unwrap();
        assert!(report.contains("64 solid interior outliers"));
    }

    #[test]
    fn parity_spends_its_outlier_budget_only_at_edges() {
        let dir = tempfile::tempdir().unwrap();
        let mut pixels = [[0, 0, 0, 255]; 5];
        pixels[3..].fill([80, 80, 80, 255]);
        let expected = RgbaImage::from_rgba8([5, 1], pixels.concat()).unwrap();
        pixels[2][0] = 12;
        let budget = PixelBudget::Parity(GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 1,
        });
        let compare = |pixels: &[[u8; 4]]| {
            let actual = RgbaImage::from_rgba8([5, 1], pixels.concat()).unwrap();
            compare_golden(
                Path::new("edge"),
                &expected,
                &actual,
                budget,
                "CPU/GPU parity",
                Some(dir.path()),
            )
        };
        compare(&pixels).unwrap();
        pixels[0][0] = 3;
        assert!(matches!(
            compare(&pixels),
            Err(GoldenError::Difference { pixels: 2, .. })
        ));
    }

    #[test]
    fn mismatch_gallery_embeds_pngs_and_highlights_alpha_and_missing_coordinates() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("shape.png");
        let mut image = RgbaImage {
            size: [2, 1],
            bytes: vec![10, 20, 30, 255, 50, 60, 70, 255],
        };
        image
            .write_png(File::create_new(&fixture).unwrap())
            .unwrap();
        let expected = RgbaImage::read_png(&fixture).unwrap();

        image.bytes[3] = 0;
        let GoldenError::Difference {
            pixels,
            diagnostics: alpha_dir,
            ..
        } = compare_golden(
            &fixture,
            &expected,
            &image,
            PixelBudget::Uniform(GoldenTolerance::default()),
            "CPU test",
            Some(dir.path()),
        )
        .unwrap_err()
        else {
            panic!("expected alpha difference")
        };
        assert_eq!(pixels, 1);
        let diff = RgbaImage::read_png(&alpha_dir.join("diff.png")).unwrap();
        assert_eq!(diff.pixel(0, 0), Some([255; 4]));
        assert_eq!(diff.pixel(1, 0), Some([0, 0, 0, 255]));
        assert_eq!(
            RgbaImage::read_png(&alpha_dir.join("expected.png")).unwrap(),
            expected
        );
        assert_eq!(
            RgbaImage::read_png(&alpha_dir.join("actual.png")).unwrap(),
            image
        );
        let report = fs::read_to_string(alpha_dir.join("report.html")).unwrap();
        for name in ["expected.png", "actual.png", "diff.png"] {
            let bytes = fs::read(alpha_dir.join(name)).unwrap();
            assert!(report.contains(&format!("data:image/png;base64,{}", STANDARD.encode(bytes))));
        }

        image.bytes[3] = 255;
        image.size = [1, 2];
        let GoldenError::Difference {
            pixels,
            expected,
            actual,
            diagnostics: size_dir,
            ..
        } = compare_golden(
            &fixture,
            &expected,
            &image,
            PixelBudget::Uniform(GoldenTolerance::default()),
            "CPU test",
            Some(dir.path()),
        )
        .unwrap_err()
        else {
            panic!("expected size difference")
        };
        assert_eq!((pixels, expected, actual), (2, [2, 1], [1, 2]));
        assert_ne!(alpha_dir, size_dir);
        let diff = RgbaImage::read_png(&size_dir.join("diff.png")).unwrap();
        assert_eq!(diff.pixel(0, 1), Some([255, 0, 255, 255]));
        assert_eq!(diff.pixel(1, 0), Some([255, 0, 255, 255]));
    }
}
