use std::sync::{Arc, LazyLock};

use fret_core::{SurfaceMapping, layout::ViewportMetrics};

use crate::{UiValue, expr::ExprType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorScheme {
    Light,
    Dark,
}

/// Minimum logical widths for the four `$env.bp` buckets, in ascending order.
/// Widths below `sm` fall in the smallest bucket.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Breakpoints {
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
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
    pub viewport: ViewportMetrics,
    pub dpi: f32,
    pub scale: f32,
    pub color_scheme: Option<ColorScheme>,
    pub high_contrast: bool,
    pub reduced_transparency: bool,
    pub reduced_motion: Option<bool>,
    /// Accessible text size multiplier, independent of DPI and UI zoom.
    pub font_scale: f32,
    pub hdr_headroom: f32,
    pub breakpoints: Breakpoints,
}

pub(crate) const NAMES: [&str; 15] = [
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
    "$env.color-scheme",
    "$env.high-contrast",
    "$env.reduced-transparency",
    "$env.font-scale",
    "$env.hdr-headroom",
];
pub(crate) const METRIC_COUNT: usize = 10;

static BREAKPOINTS: LazyLock<[Arc<str>; 4]> =
    LazyLock::new(|| ["sm", "md", "lg", "xl"].map(Arc::from));
static COLOR_SCHEMES: LazyLock<[Arc<str>; 2]> = LazyLock::new(|| ["light", "dark"].map(Arc::from));

impl SurfaceEnvironment {
    /// Whether `name` identifies a value published independently for each presenting surface.
    pub fn supports_token(name: &str) -> bool {
        NAMES.contains(&name)
    }

    pub fn new(viewport: ViewportMetrics, dpi: f32, scale: f32) -> Self {
        Self {
            viewport,
            dpi,
            scale,
            color_scheme: None,
            high_contrast: false,
            reduced_transparency: false,
            reduced_motion: None,
            font_scale: 1.0,
            hdr_headroom: 1.0,
            breakpoints: Breakpoints::default(),
        }
    }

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
        ]
    }

    pub(crate) fn preferences(self) -> [UiValue; 5] {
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
        ]
    }
}

pub(crate) fn system_type(name: &str) -> Option<ExprType> {
    use crate::ValueKind::*;

    let kind = match name {
        "$env.vw" | "$env.vh" | "$env.safe-top" | "$env.safe-right" | "$env.safe-bottom"
        | "$env.safe-left" | "$env.dpi" | "$env.scale" | "$env.font-scale"
        | "$env.hdr-headroom" => F64,
        "$env.safe-area" => Vec4,
        "$env.bp" | "$locale.dir" | "$locale.tag" | "ui.input.device" => Str,
        "$locale.rev" => I64,
        "$env.high-contrast" | "$env.reduced-transparency" | "$env.reduced-motion" => Bool,
        "$env.color-scheme" => return Some(ExprType::new(Str, true)),
        input => match input.strip_prefix("$input.")?.rsplit('.').next()? {
            "device" | "glyph-family" => Str,
            "engaged" => Bool,
            _ => return None,
        },
    };
    Some(ExprType::new(kind, false))
}
