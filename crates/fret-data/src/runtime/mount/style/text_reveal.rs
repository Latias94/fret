//! Retains text reveal, effects, and editor paint overrides.

use super::super::{BundleError, FretBundle, tree_error, vm};
use fret_core::{NodeId, UiTree};
use fret_loader::schema::VisibleCharsModeKeyword;
use fret_render::Color;

#[derive(Default, Clone, Copy)]
pub(super) struct TextReveal {
    pub(super) visible_chars: Option<Option<u32>>,
    pub(super) visible_ratio: Option<Option<f32>>,
    pub(super) visible_chars_mode: Option<fret_core::text::VisibleCharsMode>,
    pub(super) text_effect: Option<Option<fret_core::text::TextEffect>>,
    pub(super) caret_color: Option<Option<fret_render::Color>>,
    pub(super) selection_color: Option<Option<fret_render::Color>>,
    pub(super) placeholder_color: Option<Option<fret_render::Color>>,
}

impl TextReveal {
    pub(super) fn project_chars(&mut self, value: vm::ValueRef<'_>) {
        if value.is_null() == Ok(true) {
            self.visible_chars = Some(None);
        } else if let Some(count) = value
            .as_i64()
            .and_then(|n| u32::try_from(n).ok())
            .or_else(|| value.as_u64().and_then(|n| u32::try_from(n).ok()))
        {
            self.visible_chars = Some(Some(count));
        }
    }

    pub(super) fn project_ratio(&mut self, value: vm::ValueRef<'_>) {
        if value.is_null() == Ok(true) {
            self.visible_ratio = Some(None);
        } else if let Some(ratio) = value.as_f64().filter(|n| n.is_finite()) {
            self.visible_ratio = Some(Some((ratio as f32).clamp(0.0, 1.0)));
        }
    }

    pub(super) fn project_mode(
        &mut self,
        value: vm::ValueRef<'_>,
        bundle: &FretBundle,
        tree: &vm::Scratch<'_>,
    ) {
        let mode = value
            .as_u64()
            .and_then(VisibleCharsModeKeyword::from_hash)
            .or_else(|| {
                let text = value.as_text()?.resolve(tree, bundle.text_bytes())?;
                VisibleCharsModeKeyword::from_name(match text {
                    "before-shaping" => "before_shaping",
                    "after-shaping" => "after_shaping",
                    name => name,
                })
            });
        if let Some(mode) = mode {
            use fret_core::text::VisibleCharsMode as M;
            self.visible_chars_mode = Some(match mode {
                VisibleCharsModeKeyword::BeforeShaping => M::BeforeShaping,
                VisibleCharsModeKeyword::AfterShaping => M::AfterShaping,
            });
        }
    }

    pub(super) fn project_effect(
        &mut self,
        value: vm::ValueRef<'_>,
        bundle: &FretBundle,
        tree: &vm::Scratch<'_>,
    ) {
        if value.is_null() == Ok(true) {
            self.text_effect = Some(None);
        } else if let Some(effect) = value
            .as_text()
            .and_then(|text| text.resolve(tree, bundle.text_bytes()))
            .and_then(crate::patch::parse_text_effect)
        {
            self.text_effect = Some(effect);
        }
    }

    pub(super) fn project_color(target: &mut Option<Option<Color>>, value: vm::ValueRef<'_>) {
        if value.is_null() == Ok(true) {
            *target = Some(None);
        } else if let Some(color) = value.as_color() {
            *target = Some(Some(color));
        }
    }

    const CHARS: u8 = 1 << 0;
    const RATIO: u8 = 1 << 1;
    const MODE: u8 = 1 << 2;
    const EFFECT: u8 = 1 << 3;
    const CARET: u8 = 1 << 4;
    const SELECTION: u8 = 1 << 5;
    const PLACEHOLDER: u8 = 1 << 6;

    fn mask(&self) -> u8 {
        (u8::from(self.visible_chars.is_some()) * Self::CHARS)
            | (u8::from(self.visible_ratio.is_some()) * Self::RATIO)
            | (u8::from(self.visible_chars_mode.is_some()) * Self::MODE)
            | (u8::from(self.text_effect.is_some()) * Self::EFFECT)
            | (u8::from(self.caret_color.is_some()) * Self::CARET)
            | (u8::from(self.selection_color.is_some()) * Self::SELECTION)
            | (u8::from(self.placeholder_color.is_some()) * Self::PLACEHOLDER)
    }

    pub(super) fn publish(
        self,
        tree: &mut UiTree,
        id: NodeId,
        previous_mask: u8,
    ) -> Result<u8, BundleError> {
        let mask = self.mask();
        if mask == 0 && previous_mask == 0 {
            return Ok(0);
        }
        if tree.text_content(id).is_none() {
            return Ok(0);
        }
        let mut style = tree.text_style(id).cloned().unwrap_or_default();
        if let Some(chars) = self.visible_chars {
            style.visible_chars = chars;
        } else if previous_mask & Self::CHARS != 0 {
            style.visible_chars = None;
        }
        if let Some(ratio) = self.visible_ratio {
            style.visible_ratio = ratio;
        } else if previous_mask & Self::RATIO != 0 {
            style.visible_ratio = None;
        }
        if let Some(mode) = self.visible_chars_mode {
            style.visible_chars_mode = mode;
        } else if previous_mask & Self::MODE != 0 {
            style.visible_chars_mode = fret_core::text::VisibleCharsMode::AfterShaping;
        }
        if let Some(effect) = self.text_effect {
            style.text_effect = effect;
        } else if previous_mask & Self::EFFECT != 0 {
            style.text_effect = None;
        }
        if let Some(color) = self.caret_color {
            style.caret_color = color;
        } else if previous_mask & Self::CARET != 0 {
            style.caret_color = None;
        }
        if let Some(color) = self.selection_color {
            style.selection_color = color;
        } else if previous_mask & Self::SELECTION != 0 {
            style.selection_color = None;
        }
        if let Some(color) = self.placeholder_color {
            style.placeholder_color = color;
        } else if previous_mask & Self::PLACEHOLDER != 0 {
            style.placeholder_color = None;
        }
        let next = (style != fret_core::text::TextStyle::default()).then_some(style);
        tree.node_mut(id)
            .map_err(tree_error)?
            .set_text_style(next)
            .map_err(tree_error)?;
        Ok(mask)
    }
}
