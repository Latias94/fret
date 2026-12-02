//! Native Parley text layout and per-node caches for measurement and drawing.

mod bidi;
mod cache;
mod edit;
mod geometry;
mod gestures;
mod history;
mod ime;
mod semantics;
mod style;
mod typography;

pub use cache::{CjkLocale, GlyphFont, TextLayoutCache};
pub use geometry::Caret;
pub use ime::{ImePurpose, ImeQuery, Utf16Range};
pub use semantics::SemanticTextRun;
pub use style::{
    FontFeatureSettings, FontVariationSettings, TextDecoration, TextDecorationLine, TextShadow,
    TextStroke,
};

use std::{
    num::NonZeroU32,
    ops::Range,
    sync::{Arc, LazyLock},
};

use fret_render::{Color, DrawCmd, DrawList, Rect};
use parley::{BoundingBox, Layout};
use smol_str::SmolStr;

use geometry::EditViewport;
pub(crate) use geometry::{TextBlock, TextPresentation};
use gestures::SelectionGesture;
pub use parley::fontique::Blob;
pub use parley::{
    Affinity, Alignment, FontData, FontStyle, FontWeight, GenericFamily, InlineBox, InlineBoxKind,
    LineHeight, VerticalAlign,
};
pub use typography::TextOverflow;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FirstLine {
    pub(crate) baseline: f32,
    pub(crate) block: TextBlock,
}

use crate::{
    layout::{DEFAULT_ROOT_FONT_SIZE, Direction, Length},
    tree::{accessors, parse_enum, records},
    value::{UiValue, update, update_str},
};

records! {
    #[derive(Clone, Default, PartialEq)]
    /// Styling over a UTF-8 byte range. Later spans override earlier ones per property.
    pub struct TextSpan {
        pub range: Range<usize>, pub color: Option<Color>, pub weight: Option<FontWeight>, pub size: Option<f32>,
        pub underline: bool, pub strikethrough: bool, pub overline: bool, pub decoration_color: Option<Color>,
    }
    #[derive(Clone, Default, PartialEq)]
    /// In-flow inline boxes occupy a U+FFFC at their UTF-8 byte index.
    pub struct RichText { pub text: SmolStr, pub spans: Vec<TextSpan>, pub inline_boxes: Vec<InlineBox> }
    #[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
    /// Paragraph direction used for shaping and logical alignment.
    pub enum TextDirection { #[default] Auto, Inherit, Ltr, Rtl, }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Placement of the shaped lines inside the node's content box.
    pub enum TextVerticalAlign { #[default] Top, Center, Bottom }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Adjusts the measured text box without removing glyph ink.
    pub enum TextBoxTrim {
        /// Trim single-line controls and leave ordinary text unchanged.
        #[default]
        Auto,
        None,
        /// Measure from the first cap top to the last alphabetic baseline.
        CapAlphabetic,
        /// Measure from the first cap top, retaining space below the last baseline.
        CapBaseline,
    }
}

#[derive(Debug, Clone, Copy)]
pub enum TextContent<'a> {
    Plain(&'a str),
    Rich(&'a Arc<RichText>),
}
impl<'a> From<&'a str> for TextContent<'a> {
    fn from(text: &'a str) -> Self {
        Self::Plain(text)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Brush {
    color: Option<Color>,
    overline: bool,
    decoration_color: Option<Color>,
}

impl Brush {
    fn color(color: Color) -> Self {
        Self {
            color: Some(color),
            ..Self::default()
        }
    }
}

type TextLayout = Layout<Brush>;

// Declare each field, its default, and any conversion between authored and cached styles.
macro_rules! text_styles {
    ($style:ident, $size:ident, $value:ident, $borrow:lifetime;
        $($(#[$doc:meta])* $field:ident: $ty:ty = $default:expr
            $(=> $borrowed:ty => $view:expr => $owned:expr)?
            $(; $name:literal => $read:expr)?,)+
    ) => {
        /// Shaping, line layout, and paint properties stored sparsely on the tree.
        #[derive(Debug, Clone, PartialEq)]
        #[non_exhaustive]
        pub struct TextStyle { $($(#[$doc])* pub $field: $ty,)+ }
        /// Shaping inputs with borrowed strings, resolved direction, and logical pixel size.
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct ResolvedTextStyle<$borrow> {
            $(pub $field: text_styles!(@type $ty $(=> $borrowed)?),)+
        }

        static DEFAULT_TEXT_STYLE: LazyLock<TextStyle> = LazyLock::new(TextStyle::default);
        impl Default for TextStyle {
            fn default() -> Self { Self { $($field: $default,)+ } }
        }

        impl TextStyle {
            pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self { edit(&mut self); self }

            pub(crate) fn update_property(&mut self, name: &str, $value: &UiValue) -> Option<bool> {
                Some(match (name, $value) {
                    $( $(($name, UiValue::Null) => update(&mut self.$field, $default),)? )+
                    $( $(($name, _) => update(&mut self.$field, $read),)? )+
                    ("font-family", UiValue::Null) => update(&mut self.font_family, DEFAULT_TEXT_STYLE.font_family.clone()),
                    ("font-family", UiValue::Str(value)) => update_str(&mut self.font_family, value),
                    _ => return self.update_effect(name, $value),
                })
            }

            fn resolved(&self, $size: f32) -> ResolvedTextStyle<'_> {
                let $style = self;
                ResolvedTextStyle { $($field: text_styles!(@value $style.$field $(=> $view)?),)+ }
            }
        }

        impl ResolvedTextStyle<'_> {
            fn to_cached(self) -> TextStyle {
                let $style = self;
                TextStyle { $($field: text_styles!(@value $style.$field $(=> $owned)?),)+ }
            }
        }
    };
    (@type $ty:ty => $borrowed:ty) => { $borrowed };
    (@type $ty:ty) => { $ty };
    (@value $field:expr => $converted:expr) => { $converted };
    (@value $field:expr) => { $field };
}

text_styles! {
    style, size, value, 'a;
    /// CSS font-family list, in fallback order.
    font_family: SmolStr = SmolStr::new_inline("sans-serif")
        => &'a SmolStr => &style.font_family => style.font_family.clone(),
    /// Font size in logical pixels (`Px`) or relative to the viewport root font (`Rem`).
    font_size: Length = Length::Px(DEFAULT_ROOT_FONT_SIZE) => f32 => size => Length::Px(style.font_size);
        "font-size" => match value {
            UiValue::Length(Length::Rem(size)) if size.is_finite() => Length::Rem(*size),
            _ => Length::Px(value.pixel_scalar()?),
        },
    font_weight: FontWeight = FontWeight::NORMAL; "font-weight" => FontWeight::new(value.pixel_scalar()?),
    font_style: FontStyle = FontStyle::Normal; "font-style" => style::font_style(value)?,
    /// Native font metrics by default. A numeric property specifies logical pixels.
    line_height: LineHeight = LineHeight::NORMAL; "line-height" => typography::line_height(value)?,
    /// Extra space between characters, in logical pixels. Negative values tighten spacing.
    letter_spacing: f32 = 0.0; "letter-spacing" => match value.as_str() {
        Some("normal") => 0.0,
        _ => value.pixel_scalar()?,
    },
    /// Requests the OpenType `tnum` feature from the selected font.
    tabular_nums: bool = false; "font-variant-numeric" => match value.as_str()? {
        "normal" => false, "tabular" => true, _ => return None,
    },
    font_features: FontFeatureSettings = FontFeatureSettings::new()
        => &'a FontFeatureSettings => &style.font_features => style.font_features.clone();
        "font-features" => style::font_features(value)?,
    font_variations: FontVariationSettings = FontVariationSettings::new()
        => &'a FontVariationSettings => &style.font_variations => style.font_variations.clone();
        "font-variations" => style::font_variations(value)?,
    text_box_trim: TextBoxTrim = TextBoxTrim::Auto; "text-box-trim" =>
        parse_enum!(value, TextBoxTrim, "auto" => Auto, "none" => None,
            "cap-alphabetic" => CapAlphabetic, "cap-baseline" => CapBaseline),
    shadow: Option<TextShadow> = None,
    stroke: Option<TextStroke> = None,
    decoration: TextDecoration = TextDecoration::default(),
    text_overflow: TextOverflow = TextOverflow::Clip; "text-overflow" =>
        parse_enum!(value, TextOverflow, "clip" => Clip, "ellipsis" => Ellipsis),
    /// Limits measured height and display lines. Editable and selectable text can scroll through
    /// the full layout, which also supplies accessibility text.
    max_lines: Option<NonZeroU32> = None; "max-lines" => typography::max_lines(value)?,
    /// Enables soft wrapping. Explicit line breaks are always preserved.
    wrap: bool = true; "wrap" => match value { UiValue::Bool(wrap) => *wrap, _ => return None },
    alignment: Alignment = Alignment::Start; "text-align" =>
        parse_enum!(value, Alignment, "start" => Start, "end" => End, "left" => Left,
            "right" => Right, "center" => Center, "justify" => Justify),
    direction: TextDirection = TextDirection::Auto; "text-direction" =>
        parse_enum!(value, TextDirection, "ltr" => Ltr, "rtl" => Rtl, "auto" => Auto, "inherit" => Inherit),
    locale: Option<SmolStr> = None => Option<&'a SmolStr> => style.locale.as_ref() => style.locale.cloned();
        "locale" => match value {
            UiValue::Null => None,
            UiValue::Str(value) => Some(Arc::clone(value).into()),
            _ => return None,
        },
}

impl TextStyle {
    accessors! {
        /// Applies a shaping property from a retained binding.
        #[must_use]
        pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool =
            self.update_property(name, value).is_some();
        pub(crate) fn defaulted(style: Option<&Self>) -> &Self = style.unwrap_or(&DEFAULT_TEXT_STYLE);
    }

    /// Resolves shaping inputs against the layout direction, root locale, and root font size.
    pub fn resolve<'a>(
        &'a self,
        direction: Direction,
        locale: Option<&'a SmolStr>,
        root_font_size: f32,
    ) -> ResolvedTextStyle<'a> {
        let font_size = match self.font_size {
            Length::Px(px) => px,
            Length::Rem(rem) => rem * root_font_size,
            _ => 0.0,
        };
        let direction = match (self.direction, direction) {
            (TextDirection::Inherit, Direction::Ltr) => TextDirection::Ltr,
            (TextDirection::Inherit, Direction::Rtl) => TextDirection::Rtl,
            (direction, _) => direction,
        };
        ResolvedTextStyle {
            direction,
            locale: self.locale.as_ref().or(locale),
            ..self.resolved(positive_or(font_size, 0.0))
        }
    }
}

impl ResolvedTextStyle<'_> {
    fn normalized(mut self, scale: f32) -> (Self, f32) {
        self.font_size = positive_or(self.font_size, 0.0);
        self.line_height = typography::normalize_line_height(self.line_height);
        if !self.letter_spacing.is_finite() {
            self.letter_spacing = 0.0;
        }
        (self, positive_or(scale, 1.0))
    }
}

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    #[non_exhaustive]
    /// Behavior for an authored text input.
    pub struct TextEditConfig {
        pub multiline: bool,
        pub submit_on_primary_enter: bool,
        pub clear_on_escape: bool,
        pub mask: char,
    }
    #[derive()]
    struct Composition { marked: Range<usize>, replaced: String, selection: history::EditSelection }
    #[derive(Default)]
    /// Sparse editor state. Offsets in the draft are UTF-8 byte indices.
    pub struct TextEditState {
        config: Option<TextEditConfig>, draft: SmolStr, original: Option<SmolStr>, selection: [usize; 2],
        selectable: bool, selection_gesture: Option<SelectionGesture>,
        affinity: [Affinity; 2], preferred_x: Option<f32>,
        composition: Option<Composition>, published: bool, viewport: EditViewport,
        history: history::EditHistory, pending_ime_commit: bool,
    }
}

impl Default for TextEditConfig {
    fn default() -> Self {
        Self {
            multiline: false,
            submit_on_primary_enter: false,
            clear_on_escape: false,
            mask: '●',
        }
    }
}

impl TextEditConfig {
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }
}
accessors! {
    fn positive_or(value: f32, fallback: f32) -> f32 =
        if value.is_finite() && value > 0.0 { value } else { fallback };
    fn first_line_caret(bounds: Rect, font_size: f32) -> Rect = Rect::new(bounds.x, bounds.y, 1.0, font_size);
    fn logical_rect(layout: &TextLayout, bounds: Rect, r: BoundingBox) -> Rect = {
        let scale = layout.scale();
        Rect::new(
            bounds.x + r.x0 as f32 / scale, bounds.y + r.y0 as f32 / scale,
            (r.x1 - r.x0) as f32 / scale, (r.y1 - r.y0) as f32 / scale,
        )
    };
    fn paint_mark(out: &mut DrawList, bounds: Rect, fill: Color) -> () = out.push(DrawCmd::SdfQuad {
        bounds, fill, border_width: Default::default(), paint: None, opacity: 1.0,
    });
}
