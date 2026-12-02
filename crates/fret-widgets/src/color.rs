//! Hostless state and sRGB conversion for the Studio color picker.

use fret_core::{NodeId, NodeKind, PathId, TreeId, UiAction, UiTree, UiValue, layout::Length};
use fret_data::{DataStore, patch::MountedBlueprint};
use fret_render::Color;
use smol_str::{SmolStr, format_smolstr};

/// Bounded HSV coordinates in perceptual sRGB. Hue is in degrees, with both
/// endpoints of `0..=360` representing red. Saturation and value are in `0..=1`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Hsv {
    hue: f32,
    saturation: f32,
    value: f32,
}

impl Hsv {
    /// Clamps finite coordinates to their ranges and maps non-finite coordinates to zero.
    pub fn new(hue: f32, saturation: f32, value: f32) -> Self {
        Self {
            hue: bounded(hue, 360.0),
            saturation: unit(saturation),
            value: unit(value),
        }
    }

    pub fn components(self) -> [f32; 3] {
        [self.hue, self.saturation, self.value]
    }

    pub fn from_color(color: Color) -> Self {
        Self::with_hint(color, Self::default())
    }

    /// Decodes HSV's sRGB coordinates into the renderer's linear color space.
    pub fn to_color(self, alpha: f32) -> Color {
        let sector = self.hue.rem_euclid(360.0) / 60.0;
        let chroma = self.saturation * self.value;
        let secondary = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
        let rgb = match sector as u32 {
            0 => [chroma, secondary, 0.0],
            1 => [secondary, chroma, 0.0],
            2 => [0.0, chroma, secondary],
            3 => [0.0, secondary, chroma],
            4 => [secondary, 0.0, chroma],
            _ => [chroma, 0.0, secondary],
        };
        let [r, g, b] = rgb.map(|component| unit(component + (self.value - chroma)));
        Color::from_srgb(r, g, b, unit(alpha))
    }

    pub(crate) fn with_hint(color: Color, hint: Self) -> Self {
        let [r, g, b] = srgb(color);
        let value = r.max(g).max(b);
        let chroma = value - r.min(g).min(b);
        let saturation = if value == 0.0 {
            hint.saturation
        } else {
            chroma / value
        };
        let hue = if chroma == 0.0 {
            hint.hue
        } else {
            let sector = if value == r {
                (g - b) / chroma
            } else if value == g {
                (b - r) / chroma + 2.0
            } else {
                (r - g) / chroma + 4.0
            };
            let hue = (sector * 60.0).rem_euclid(360.0);
            if hue == 0.0 && hint.hue == 360.0 {
                360.0
            } else {
                hue
            }
        };
        Self::new(hue, saturation, value)
    }
}

/// Parses `#RRGGBB` or `#RRGGBBAA`. Hex RGB is sRGB and alpha is linear.
pub fn parse_hex(input: &str) -> Option<Color> {
    let hex = input.trim().strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |start| u8::from_str_radix(hex.get(start..start + 2)?, 16).ok();
    let alpha = if hex.len() == 8 { byte(6)? } else { 255 };
    Some(Color::from_srgb8(byte(0)?, byte(2)?, byte(4)?, alpha))
}

/// Formats linear color as uppercase sRGB hex, including alpha when it rounds below 255.
pub fn format_hex(color: Color) -> SmolStr {
    let [r, g, b] = srgb(color).map(to_byte);
    let a = to_byte(color.a);
    if a == 255 {
        format_smolstr!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format_smolstr!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

fn to_byte(value: f32) -> u8 {
    (unit(value) * 255.0).round() as u8
}

pub(crate) fn srgb(color: Color) -> [f32; 3] {
    [color.r, color.g, color.b].map(|component| match unit(component) {
        1.0 => 1.0,
        linear if linear <= 0.003_130_8 => linear * 12.92,
        linear => 1.055 * linear.powf(1.0 / 2.4) - 0.055,
    })
}

fn bounded(value: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, max)
    } else {
        0.0
    }
}

pub(crate) fn unit(value: f32) -> f32 {
    bounded(value, 1.0)
}

const CHANNEL_NAMES: [&str; 7] = ["h", "s", "v", "r", "g", "b", "a"];

#[derive(Debug)]
struct ColorPaths {
    channels: [PathId; 7],
    hex: PathId,
    invalid: PathId,
    mixed: PathId,
    read_only: PathId,
    has_alpha: PathId,
    plane_hue: PathId,
    cursor_x: PathId,
    cursor_y: PathId,
}

/// Attaches to an authored Studio `ColorPickerPopover`. The view keeps its values
/// in mount-local paths. A [`BuiltInspector`](crate::BuiltInspector) edits the host's
/// reflected selection and records changes in the document's history.
#[derive(Debug)]
pub struct ColorPickerController {
    pub(crate) tree: TreeId,
    pub(crate) panel: NodeId,
    pub(crate) sv: NodeId,
    pub(crate) hex: NodeId,
    pub(crate) hsv: Hsv,
    pub(crate) selection: Option<(NodeId, u64, SmolStr)>,
    paths: ColorPaths,
}

impl ColorPickerController {
    /// Resolves one picker's local state from its `sv` viewport. Call again when a
    /// remount replaces the viewport.
    pub fn attach(tree: &UiTree, mount: &MountedBlueprint, sv: NodeId) -> Option<Self> {
        if mount.tree_id() != tree.id()
            || mount.part(sv) != Some("sv")
            || !matches!(tree.kind(sv), Some(NodeKind::Viewport { .. }))
        {
            return None;
        }
        let instance = mount.instance(sv)?;
        let path = |name| mount.local_path_for("ColorPickerPopover", instance, name);
        let mut channels = [PathId::LOCALE_REV; 7];
        for (channel, name) in channels.iter_mut().zip(CHANNEL_NAMES) {
            *channel = path(name)?;
        }
        let panel = tree.parent(sv)?;
        Some(Self {
            tree: tree.id(),
            panel,
            sv,
            hex: tree.find_by_key(panel, "color-picker-hex")?,
            hsv: Hsv::default(),
            selection: None,
            paths: ColorPaths {
                channels,
                hex: path("hex")?,
                invalid: path("hex_invalid")?,
                mixed: path("mixed")?,
                read_only: path("read_only")?,
                has_alpha: path("has_alpha")?,
                plane_hue: path("plane_hue")?,
                cursor_x: path("cursor_x")?,
                cursor_y: path("cursor_y")?,
            },
        })
    }

    /// The viewport that owns the captured SV gesture.
    pub fn sv(&self) -> NodeId {
        self.sv
    }

    /// The popup layer root.
    pub fn panel(&self) -> NodeId {
        self.panel
    }

    pub(crate) fn channel(&self, path: PathId) -> Option<usize> {
        self.paths.channels.iter().position(|&id| id == path)
    }

    pub(crate) fn owns_action(&self, action: &UiAction) -> bool {
        matches!(action, UiAction::SetPath { source, path, surface, channel: None, .. }
            if surface.tree == self.tree && (self.channel(*path).is_some()
                || *source == self.hex && *path == self.paths.hex))
    }

    pub(crate) fn invalid_hex(&self, store: &mut DataStore, invalid: bool) {
        let _ = store.set(self.paths.invalid, UiValue::Bool(invalid));
    }

    pub(crate) fn restore_hex(&self, tree: &mut UiTree, store: &mut DataStore) {
        self.invalid_hex(store, false);
        if let Some(text) = store.get(self.paths.hex).and_then(UiValue::as_str) {
            let _ = tree.cancel_text_editing(self.hex);
            let _ = tree
                .node_mut(self.hex)
                .and_then(|mut node| node.set_text(text));
        }
    }

    pub(crate) fn publish(
        &self,
        store: &mut DataStore,
        color: Color,
        channels: [Option<f32>; 7],
        mixed: bool,
        read_only: bool,
        has_alpha: bool,
    ) {
        let [hue, s, v] = self.hsv.components();
        for (path, value) in self.paths.channels.into_iter().zip(channels) {
            let _ = store.set(
                path,
                value.map_or(UiValue::Null, |v| UiValue::F64(v.into())),
            );
        }
        let _ = store.set(self.paths.mixed, UiValue::Bool(mixed));
        let _ = store.set(self.paths.read_only, UiValue::Bool(read_only));
        let _ = store.set(self.paths.has_alpha, UiValue::Bool(has_alpha));
        let _ = store.set(self.paths.plane_hue, UiValue::F64(hue.into()));
        let _ = store.set(
            self.paths.cursor_x,
            UiValue::Length(Length::Percent(s * 100.0)),
        );
        let _ = store.set(
            self.paths.cursor_y,
            UiValue::Length(Length::Percent((1.0 - v) * 100.0)),
        );
        let hex = if mixed {
            UiValue::from("")
        } else {
            let shown = if has_alpha {
                color
            } else {
                Color { a: 1.0, ..color }
            };
            UiValue::from(format_hex(shown).as_str())
        };
        let _ = store.set(self.paths.hex, hex);
    }
}
