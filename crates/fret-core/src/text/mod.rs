//! Native Parley text layout and per-node caches for measurement and drawing.

mod bidi;
mod cache;
mod edit;
mod effect;
mod geometry;
mod gestures;
mod history;
mod ime;
mod reveal;
mod rich;
mod semantics;
mod session;
mod style;
mod typography;
mod whitespace;

pub use cache::{CjkLocale, FullTextMetrics, GlyphFont, TextLayoutCache};
pub use effect::{TextEffect, TextModifierRange, TextModifierUnit};
pub use geometry::Caret;
pub use ime::{EnterKeyHint, ImeCommitStamp, ImePurpose, ImeQuery, InputMode, Utf16Range};
pub use reveal::{
    VisibleCharsMode, next_reveal_grapheme, reveal_grapheme_at, reveal_grapheme_count,
};
pub use rich::{
    HoldAction, MirrorPolicy, RichSpan, RichSpanHit, RichToken, RichTokenPaint, RichTokenVisual,
};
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
    Affinity, Alignment, FontData, FontStyle, FontWeight, GenericFamily, InlineBox, LineHeight,
    OverflowWrap, VerticalAlign, WordBreak,
};
pub(crate) use session::TextInputStamp;
pub use typography::{TextOverflow, WhiteSpace};

#[derive(Clone, Copy, Debug)]
pub(crate) struct FirstLine {
    pub(crate) baseline: f32,
    pub(crate) block: TextBlock,
}

use crate::{
    OccupantEpoch,
    layout::{DEFAULT_ROOT_FONT_SIZE, Direction, Length},
    tree::{accessors, parse_enum, records},
    value::{UiValue, update, update_str},
};

records! {
    #[derive(Clone, Default, PartialEq)]
    /// Styling over a UTF-8 byte range. Later spans override earlier ones per property.
    pub struct TextSpan {
        /// Half-open UTF-8 byte range in the source string.
        pub range: Range<usize>,
        /// Foreground color override for glyphs in the span.
        pub color: Option<Color>,
        /// Font weight override for shaping the span.
        pub weight: Option<FontWeight>,
        /// Font size override in logical pixels.
        pub size: Option<f32>,
        /// Draws a line below glyphs in the span.
        pub underline: bool,
        /// Draws a line through glyphs in the span.
        pub strikethrough: bool,
        /// Draws a line above glyphs in the span.
        pub overline: bool,
        /// Ink override for the span's decoration lines.
        pub decoration_color: Option<Color>,
        /// Font family list override in fallback order.
        pub font_family: Option<SmolStr>,
        /// Upright, italic, or oblique style override.
        pub font_style: Option<FontStyle>,
        /// Optional fill under the span's shaped fragments.
        pub background_color: Option<Color>,
        /// Host link identifier returned by rich-text hit testing.
        pub link_id: Option<SmolStr>,
        /// OpenType variation axes for the span.
        pub font_variations: Option<FontVariationSettings>,
        /// OpenType shaping features for the span.
        pub font_features: Option<FontFeatureSettings>,
    }
    #[derive(Clone, Default, PartialEq)]
    /// In-flow inline boxes occupy a U+FFFC at their UTF-8 byte index.
    pub struct RichText {
        /// Source text containing any inline object placeholders.
        pub text: SmolStr,
        /// Styles applied in order over source byte ranges.
        pub spans: Vec<TextSpan>,
        /// Inline boxes, positioned at their UTF-8 source indices.
        pub inline_boxes: Vec<InlineBox>,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
    /// Paragraph direction used for shaping and logical alignment.
    pub enum TextDirection {
        /// Determine the base direction from the text.
        #[default]
        Auto,
        /// Use the resolved layout direction of the node.
        Inherit,
        /// Shape and align the paragraph with a left-to-right base direction.
        Ltr,
        /// Shape and align the paragraph with a right-to-left base direction.
        Rtl,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Placement of the shaped lines inside the node's content box.
    pub enum TextVerticalAlign {
        /// Aligns the line block with the top of the content box.
        #[default]
        Top,
        /// Centers the line block vertically inside the content box.
        Center,
        /// Aligns the line block with the bottom of the content box.
        Bottom,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Adjusts the measured text box without removing glyph ink.
    pub enum TextBoxTrim {
        /// Trim single-line controls and leave ordinary text unchanged.
        #[default]
        Auto,
        /// Preserves the full height from the shaped line metrics.
        None,
        /// Measure from the first cap top to the last alphabetic baseline.
        CapAlphabetic,
        /// Measure from the first cap top, retaining space below the last baseline.
        CapBaseline,
    }
}

/// Borrowed source used for text shaping and measurement.
#[derive(Debug, Clone, Copy)]
pub enum TextContent<'a> {
    /// Plain text shaped with its surrounding node's style.
    Plain(&'a str),
    /// Shared rich text with spans and inline boxes.
    Rich(&'a Arc<RichText>),
}

impl<'a> TextContent<'a> {
    /// Borrows the UTF-8 text in a plain or rich display value.
    pub fn as_str(self) -> &'a str {
        match self {
            Self::Plain(text) => text,
            Self::Rich(rich) => &rich.text,
        }
    }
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
    background_color: Option<Color>,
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
            $($(#[$doc])* pub $field: text_styles!(@type $ty $(=> $borrowed)?),)+
        }

        static DEFAULT_TEXT_STYLE: LazyLock<TextStyle> = LazyLock::new(TextStyle::default);
        impl Default for TextStyle {
            fn default() -> Self { Self { $($field: $default,)+ } }
        }

        impl TextStyle {
            /// Applies edits to the style before it is installed or used for shaping.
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
    /// Font size, authored in logical pixels or root-font units and resolved to logical pixels.
    font_size: Length = Length::Px(DEFAULT_ROOT_FONT_SIZE) => f32 => size => Length::Px(style.font_size);
        "font-size" => match value {
            UiValue::Length(Length::Rem(size)) if size.is_finite() => Length::Rem(*size),
            _ => Length::Px(value.pixel_scalar()?),
        },
    /// Requested weight used for font selection or synthesis.
    font_weight: FontWeight = FontWeight::NORMAL; "font-weight" => FontWeight::new(value.pixel_scalar()?),
    /// Requested upright, italic, or oblique font style.
    font_style: FontStyle = FontStyle::Normal; "font-style" => style::font_style(value)?,
    /// Width ratio, where 1.0 is normal.
    font_width: f32 = 1.0; "font-width" => typography::font_width(value)?,
    /// Native font metrics by default. A numeric property specifies logical pixels.
    line_height: LineHeight = LineHeight::NORMAL; "line-height" => typography::line_height(value)?,
    /// Extra space between characters, in logical pixels. Negative values tighten spacing.
    letter_spacing: f32 = 0.0; "letter-spacing" => match value.as_str() {
        Some("normal") => 0.0,
        _ => value.pixel_scalar()?,
    },
    /// Extra space between words, in logical pixels.
    word_spacing: f32 = 0.0; "word-spacing" => match value.as_str() {
        Some("normal") => 0.0,
        _ => value.pixel_scalar()?,
    },
    /// Requests the OpenType `tnum` feature from the selected font.
    tabular_nums: bool = false; "font-variant-numeric" => match value.as_str()? {
        "normal" => false, "tabular" => true, _ => return None,
    },
    /// OpenType features. Font-specific `cvNN` and `ssNN` tags apply only to the primary family.
    font_features: FontFeatureSettings = FontFeatureSettings::new()
        => &'a FontFeatureSettings => &style.font_features => style.font_features.clone();
        "font-features" => style::font_features(value)?,
    /// Axis coordinates for variable font instances.
    font_variations: FontVariationSettings = FontVariationSettings::new()
        => &'a FontVariationSettings => &style.font_variations => style.font_variations.clone();
        "font-variations" => style::font_variations(value)?,
    /// Typographic edges used to measure the text block.
    text_box_trim: TextBoxTrim = TextBoxTrim::Auto; "text-box-trim" =>
        parse_enum!(value, TextBoxTrim, "auto" => Auto, "none" => None,
            "cap-alphabetic" => CapAlphabetic, "cap-baseline" => CapBaseline),
    /// Optional offset shadow painted under glyphs.
    shadow: Option<TextShadow> = None,
    /// Optional stroke painted around glyph outlines.
    stroke: Option<TextStroke> = None,
    /// Default decoration lines and ink for this text.
    decoration: TextDecoration = TextDecoration::default(),
    /// Clipping or ellipsis behavior for overflowing display text.
    text_overflow: TextOverflow = TextOverflow::Clip; "text-overflow" =>
        parse_enum!(value, TextOverflow, "clip" => Clip, "ellipsis" => Ellipsis, "middle-ellipsis" => MiddleEllipsis),
    /// Whether otherwise unbreakable text may wrap when it overflows.
    overflow_wrap: OverflowWrap = OverflowWrap::Normal; "overflow-wrap" =>
        parse_enum!(value, OverflowWrap, "normal" => Normal, "anywhere" => Anywhere, "break-word" => BreakWord),
    /// Rules for soft break opportunities within or between words.
    word_break: WordBreak = WordBreak::Normal; "word-break" =>
        parse_enum!(value, WordBreak, "normal" => Normal, "break-all" => BreakAll, "keep-all" => KeepAll),
    /// Whitespace collapsing and wrapping policy.
    white_space: WhiteSpace = WhiteSpace::PreWrap; "white-space" =>
        parse_enum!(value, WhiteSpace, "normal" => Normal, "nowrap" => NoWrap, "pre" => Pre, "pre-wrap" => PreWrap, "pre-line" => PreLine),
    /// Optional editor caret ink override.
    caret_color: Option<Color> = None; "caret-color" => Some(value.as_color()?),
    /// Optional editor selection fill override.
    selection_color: Option<Color> = None; "selection-color" => Some(value.as_color()?),
    /// Optional placeholder ink override for an empty editor.
    placeholder_color: Option<Color> = None; "placeholder-color" => Some(value.as_color()?),
    /// Optional maximum count of visible grapheme clusters in the logical prefix.
    visible_chars: Option<u32> = None; "visible-chars" => reveal::visible_chars(value)?,
    /// Optional visible fraction of the text's grapheme clusters in `0..=1`.
    visible_ratio: Option<f32> = None; "visible-ratio" =>
        Some(value.pixel_scalar().filter(|ratio| (0.0..=1.0).contains(ratio))?),
    /// Whether visibility affects shaping or only the resulting display.
    visible_chars_mode: VisibleCharsMode = VisibleCharsMode::AfterShaping; "visible-chars-mode" =>
        parse_enum!(value, VisibleCharsMode, "after-shaping" => AfterShaping, "before-shaping" => BeforeShaping),
    /// Paint-only glyph motion or coloring driven by `UiTree::tick_animations`.
    text_effect: Option<TextEffect> = None,
    /// Paint-only range driven by host or data progress, independent of the animation clock.
    text_modifier_range: Option<TextModifierRange> = None,
    /// Frame paint metadata for in-flow rich prompt slots.
    inline_token_paints: Option<Arc<[RichTokenPaint]>> = None
        => &'a [RichTokenPaint] => style.inline_token_paints.as_deref().unwrap_or_default()
        => (!style.inline_token_paints.is_empty()).then(|| style.inline_token_paints.into()),
    /// Limits measured height and display lines. Editable and selectable text can scroll through
    /// the full layout, which also supplies accessibility text.
    max_lines: Option<NonZeroU32> = None; "max-lines" => typography::max_lines(value)?,
    /// Enables soft wrapping. Explicit line breaks are always preserved.
    wrap: bool = true; "wrap" => match value { UiValue::Bool(wrap) => *wrap, _ => return None },
    /// Inline alignment of the shaped lines.
    alignment: Alignment = Alignment::Start; "text-align" =>
        parse_enum!(value, Alignment, "start" => Start, "end" => End, "left" => Left,
            "right" => Right, "center" => Center, "justify" => Justify),
    /// Base paragraph direction for shaping and logical alignment.
    direction: TextDirection = TextDirection::Auto; "text-direction" =>
        parse_enum!(value, TextDirection, "ltr" => Ltr, "rtl" => Rtl, "auto" => Auto, "inherit" => Inherit),
    /// Locale tag for language-sensitive shaping and font selection.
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

    pub(crate) fn layout_equivalent(&self, other: &Self) -> bool {
        self.font_size == other.font_size
            && self.resolved(0.0).for_measurement() == other.resolved(0.0).for_measurement()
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
    fn wraps(self) -> bool {
        self.wrap && self.white_space.wraps()
    }

    fn normalized(mut self, scale: f32) -> (Self, f32) {
        self.font_size = positive_or(self.font_size, 0.0);
        self.font_width = positive_or(self.font_width, 1.0);
        self.line_height = typography::normalize_line_height(self.line_height);
        if !self.letter_spacing.is_finite() {
            self.letter_spacing = 0.0;
        }
        if !self.word_spacing.is_finite() {
            self.word_spacing = 0.0;
        }
        self = self.for_measurement();
        self.stroke = None;
        self.shadow = None;
        self.visible_chars = None;
        self.visible_ratio = None;
        self.visible_chars_mode = VisibleCharsMode::AfterShaping;
        (self, positive_or(scale, 1.0))
    }

    fn for_measurement(mut self) -> Self {
        self.caret_color = None;
        self.selection_color = None;
        self.placeholder_color = None;
        self.text_effect = None;
        self.text_modifier_range = None;
        self.inline_token_paints = &[];
        if self.visible_chars_mode == VisibleCharsMode::AfterShaping {
            self.visible_chars = None;
            self.visible_ratio = None;
        }
        if self.visible_chars.is_none() && self.visible_ratio.is_none() {
            self.visible_chars_mode = VisibleCharsMode::AfterShaping;
        }
        self
    }

    fn reveal_limit(self, text: &str) -> Option<usize> {
        reveal::byte_limit(text, self.visible_chars, self.visible_ratio)
    }
}

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    #[non_exhaustive]
    /// Behavior for an authored text input.
    pub struct TextEditConfig {
        /// Allows the editor to accept line breaks.
        pub multiline: bool,
        /// Lets the platform primary modifier plus Enter submit a multiline editor.
        pub submit_on_primary_enter: bool,
        /// Clears the field on Escape when its edit route accepts the shortcut.
        pub clear_on_escape: bool,
        /// Replacement character used when the editor's text presentation is masked.
        pub mask: char,
        /// Selects the entire draft when the editor first receives focus.
        pub select_all_on_focus: bool,
        /// Collapses the selection when the editor loses focus.
        pub deselect_on_focus_loss: bool,
        /// Maximum number of Unicode scalar values after a user replacement.
        pub max_length: Option<usize>,
        /// Allows middle-button paste from the host's primary selection.
        pub middle_mouse_paste: bool,
        /// Time between caret visibility changes. `None` or zero keeps the caret solid.
        pub caret_blink_interval_ms: Option<u32>,
        /// Input purpose sent to the native IME, overridden for masked text.
        pub ime_purpose: ImePurpose,
        /// Overrides the platform keyboard layout hint for this editor.
        pub input_mode: Option<InputMode>,
        /// Labels the software keyboard's action key.
        pub enter_key_hint: Option<EnterKeyHint>,
    }
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    /// An editor document transaction. Revisions increase and are unique across incarnations.
    pub struct DocRevision(pub u64);

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct RevisionRange { editor_incarnation: u64, doc_revision: DocRevision, start: usize, end: usize }
    #[derive()]
    struct Composition { owned: ime::ImeRange, replaced: SmolStr, selection: history::EditSelection }
    #[derive()]
    struct TextDocument {
        draft: SmolStr, selection: history::EditSelection, revision: DocRevision,
        content_revision: u64, composition: Option<Composition>, history: history::EditHistory,
    }
    #[derive()]
    /// Sparse editor state. Offsets in the draft are UTF-8 byte indices.
    pub struct TextEditState {
        document: TextDocument, occupant_epoch: OccupantEpoch, editor_incarnation: u64,
        config: Option<TextEditConfig>, session: Option<session::EditorSession>, caret_elapsed: f32,
        pending_change_echoes: std::collections::VecDeque<SmolStr>,
        selectable: bool, selection_gesture: Option<SelectionGesture>,
        preferred_x: Option<f32>, published: bool, viewport: EditViewport,
        ime_commit: ime::ImeCommitState, ime_epoch: u64, text_run_epoch: u64,
        secret_baseline: Option<SecretBaseline>,
    }
}

struct SecretBaseline(SmolStr);

impl std::fmt::Debug for SecretBaseline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("<secret baseline>")
    }
}

impl Default for TextEditConfig {
    fn default() -> Self {
        Self {
            multiline: false,
            submit_on_primary_enter: false,
            clear_on_escape: false,
            mask: '●',
            select_all_on_focus: false,
            deselect_on_focus_loss: true,
            max_length: None,
            middle_mouse_paste: false,
            caret_blink_interval_ms: Some(530),
            ime_purpose: ImePurpose::Normal,
            input_mode: None,
            enter_key_hint: None,
        }
    }
}

impl TextEditConfig {
    /// Edits a configuration, typically starting from the editor defaults.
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
