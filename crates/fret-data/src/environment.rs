use std::sync::{Arc, LazyLock};

use fret_core::{
    SurfaceMapping,
    layout::{Length, ViewportMetrics},
};

use crate::UiValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The host's preferred palette for the presenting surface.
pub enum ColorScheme {
    /// Prefer the light palette.
    Light,
    /// Prefer the dark palette.
    Dark,
}

/// Minimum logical widths for the four `$env.bp` buckets, in ascending order.
/// Widths below `sm` fall in the smallest bucket.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Breakpoints {
    /// Minimum logical width for `sm`, also used below this threshold.
    pub sm: f32,
    /// Minimum logical width for `md`.
    pub md: f32,
    /// Minimum logical width for `lg`.
    pub lg: f32,
    /// Minimum logical width for `xl`.
    pub xl: f32,
}

impl Default for Breakpoints {
    fn default() -> Self {
        Self {
            sm: 0.0,
            md: 640.0,
            lg: 1024.0,
            xl: 1280.0,
        }
    }
}

impl Breakpoints {
    fn index(self, width: f32) -> usize {
        [self.sm, self.md, self.lg, self.xl]
            .into_iter()
            .rposition(|minimum| width >= minimum)
            .unwrap_or(0)
    }
}

/// Window or engine values published to the tokens for one presenting root.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceEnvironment {
    /// Logical viewport geometry and safe area.
    pub viewport: ViewportMetrics,
    /// Physical pixels per inch reported by the host.
    pub dpi: f32,
    /// Physical pixels per logical unit for the presenting surface.
    pub scale: f32,
    /// Occlusion measured upward from the viewport's bottom edge in logical pixels.
    pub keyboard_inset_bottom: f32,
    /// Whether the host reports a coarse primary pointing device on this surface.
    pub pointer_coarse: bool,
    /// Explicit light or dark palette preference, if supplied.
    pub color_scheme: Option<ColorScheme>,
    /// Whether the host requests increased contrast.
    pub high_contrast: bool,
    /// Whether the host requests reduced translucency.
    pub reduced_transparency: bool,
    /// Explicit motion preference, if supplied.
    pub reduced_motion: Option<bool>,
    /// Accessible text size multiplier, independent of DPI and UI zoom.
    pub font_scale: f32,
    /// Display peak luminance relative to SDR white.
    pub hdr_headroom: f32,
    /// Linear surface units corresponding to SDR white.
    pub sdr_white_scale: f32,
    /// Logical width thresholds for responsive queries.
    pub breakpoints: Breakpoints,
}

pub(crate) const NAMES: [&str; 18] = [
    "$env.vw",
    "$env.vh",
    "$env.bp",
    "$env.safe-area",
    "$env.safe-top",
    "$env.safe-right",
    "$env.safe-bottom",
    "$env.safe-left",
    "$env.dpi",
    "$env.scale",
    "$env.keyboard-inset-bottom",
    "$env.pointer-coarse",
    "$env.color-scheme",
    "$env.high-contrast",
    "$env.reduced-transparency",
    "$env.font-scale",
    "$env.hdr-headroom",
    "$env.sdr-white-scale",
];
pub(crate) const METRIC_COUNT: usize = 12;

static BREAKPOINTS: LazyLock<[Arc<str>; 4]> =
    LazyLock::new(|| ["sm", "md", "lg", "xl"].map(Arc::from));
static COLOR_SCHEMES: LazyLock<[Arc<str>; 2]> = LazyLock::new(|| ["light", "dark"].map(Arc::from));

impl SurfaceEnvironment {
    /// Whether `name` identifies a value published independently for each presenting surface.
    pub fn supports_token(name: &str) -> bool {
        NAMES.contains(&name)
    }

    /// Creates an environment from viewport metrics and host scaling.
    pub fn new(viewport: ViewportMetrics, dpi: f32, scale: f32) -> Self {
        Self {
            viewport,
            dpi,
            scale,
            keyboard_inset_bottom: 0.0,
            pointer_coarse: false,
            color_scheme: None,
            high_contrast: false,
            reduced_transparency: false,
            reduced_motion: None,
            font_scale: 1.0,
            hdr_headroom: 1.0,
            sdr_white_scale: 1.0,
            breakpoints: Breakpoints::default(),
        }
    }

    /// Derives the environment from a presenting surface's mapping.
    pub fn for_mapping(mapping: SurfaceMapping) -> Self {
        Self::new(mapping.into(), mapping.dpi(), mapping.scale())
    }

    /// Configures the logical width thresholds for this presenting root.
    #[must_use]
    pub fn with_breakpoints(mut self, breakpoints: Breakpoints) -> Self {
        self.breakpoints = breakpoints;
        self
    }

    /// Applies a text size multiplier to this environment's initial root font size.
    #[must_use]
    pub fn with_font_scale(mut self, scale: f32) -> Self {
        let root_font_size = self.viewport.root_font_size * scale;
        if scale.is_finite() && scale > 0.0 && root_font_size.is_finite() && root_font_size > 0.0 {
            self.font_scale = scale;
            self.viewport.root_font_size = root_font_size;
        }
        self
    }

    pub(crate) fn metrics(self) -> [UiValue; METRIC_COUNT] {
        let [width, height] = self.viewport.size;
        let breakpoint = self.breakpoints.index(width);
        let edges = self.viewport.safe_area;
        let safe = [edges.top, edges.right, edges.bottom, edges.left];
        let number = |n| UiValue::F64(f64::from(n));
        [
            number(width),
            number(height),
            UiValue::Str(Arc::clone(&BREAKPOINTS[breakpoint])),
            UiValue::Vec4(safe),
            number(safe[0]),
            number(safe[1]),
            number(safe[2]),
            number(safe[3]),
            number(self.dpi),
            number(self.scale),
            UiValue::Length(Length::Px(self.keyboard_inset())),
            UiValue::Bool(self.pointer_coarse),
        ]
    }

    /// Returns the usable inset in logical pixels, bounded by the viewport height.
    pub fn keyboard_inset(self) -> f32 {
        if self.keyboard_inset_bottom.is_finite() {
            self.keyboard_inset_bottom
                .clamp(0.0, self.viewport.size[1].max(0.0))
        } else {
            0.0
        }
    }

    pub(crate) fn preferences(self) -> [UiValue; 6] {
        let scheme = match self.color_scheme {
            Some(ColorScheme::Light) => UiValue::Str(Arc::clone(&COLOR_SCHEMES[0])),
            Some(ColorScheme::Dark) => UiValue::Str(Arc::clone(&COLOR_SCHEMES[1])),
            None => UiValue::Null,
        };
        [
            scheme,
            UiValue::Bool(self.high_contrast),
            UiValue::Bool(self.reduced_transparency),
            UiValue::F64(f64::from(self.font_scale)),
            UiValue::F64(
                if self.hdr_headroom.is_finite() && self.hdr_headroom > 0.0 {
                    f64::from(self.hdr_headroom)
                } else {
                    1.0
                },
            ),
            UiValue::F64(f64::from(self.sdr_white_scale)),
        ]
    }
}

/// Resolves the reserved `$view` and `$env` token schemas for both VM entry points.
pub(crate) fn builtin_token(
    env: Option<SurfaceEnvironment>,
    schema: u16,
    slot: u16,
    rtl: bool,
    reduced_motion: bool,
) -> Option<u64> {
    let safe = env.map(|env| env.viewport.safe_area).unwrap_or_default();
    let number = |n: f32| f64::from(n).to_bits();
    let length = |n: f32| u64::from(fret_loader::LEN_TAG_PX) << 32 | u64::from(n.to_bits());
    Some(match (schema, slot) {
        (0, 0) => length(env.map_or(0.0, |env| env.viewport.size[0])),
        (0, 1) => length(env.map_or(0.0, |env| env.viewport.size[1])),
        (0, 2) => length(safe.top),
        (0, 3) => length(safe.bottom),
        (0, 4) => length(if rtl { safe.right } else { safe.left }),
        (0, 5) => length(if rtl { safe.left } else { safe.right }),
        (0, 6) => number(env.map_or(1.0, |env| env.scale)),
        (0, 7) => number(env.map_or(1.0, |env| env.font_scale)),
        (0, 8) => u64::from(rtl),
        (1, 0) => number(env.map_or(1.0, |env| env.hdr_headroom)),
        (1, 1) => number(env.map_or(1.0, |env| env.sdr_white_scale)),
        (1, 2) => u64::from(
            env.and_then(|env| env.reduced_motion)
                .unwrap_or(reduced_motion),
        ),
        (1, 3) => u64::from(env.is_some_and(|env| env.high_contrast)),
        (1, 4) => u64::from(env.is_some_and(|env| env.pointer_coarse)),
        (1, 5) => length(env.map_or(0.0, |env| env.keyboard_inset())),
        _ => return None,
    })
}
