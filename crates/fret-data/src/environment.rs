use std::sync::{Arc, LazyLock};

use fret_core::{SurfaceMapping, layout::ViewportMetrics};

use crate::UiValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorScheme {
    Light,
    Dark,
}

/// Window or engine values published to the tokens for one presenting root.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceEnvironment {
    pub viewport: ViewportMetrics,
    pub dpi: f32,
    pub scale: f32,
    pub color_scheme: Option<ColorScheme>,
    pub high_contrast: bool,
}

pub(crate) const NAMES: [&str; 12] = [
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
];
pub(crate) const METRIC_COUNT: usize = 10;

static BREAKPOINTS: LazyLock<[Arc<str>; 3]> = LazyLock::new(|| ["sm", "md", "lg"].map(Arc::from));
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
        }
    }

    pub fn for_mapping(mapping: SurfaceMapping) -> Self {
        Self::new(mapping.viewport(), mapping.dpi(), mapping.scale())
    }

    pub(crate) fn metrics(self) -> [UiValue; METRIC_COUNT] {
        let [width, height] = self.viewport.size;
        let breakpoint = match width {
            w if w < 640.0 => 0,
            w if w < 1024.0 => 1,
            _ => 2,
        };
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

    pub(crate) fn preferences(self) -> [UiValue; 2] {
        let scheme = match self.color_scheme {
            Some(ColorScheme::Light) => UiValue::Str(Arc::clone(&COLOR_SCHEMES[0])),
            Some(ColorScheme::Dark) => UiValue::Str(Arc::clone(&COLOR_SCHEMES[1])),
            None => UiValue::Null,
        };
        [scheme, UiValue::Bool(self.high_contrast)]
    }
}
