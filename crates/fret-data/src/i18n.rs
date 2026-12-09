//! Host-provided localization for declarative bindings.

use fret_core::layout::Direction;
use smol_str::SmolStr;

use crate::value::UiValue;

/// A message lookup with borrowed metadata and evaluated arguments.
#[derive(Debug, Clone, Copy)]
pub struct L10nRequest<'a> {
    /// Message key passed to the injected catalog.
    pub key: &'a str,
    /// Optional attribute within the catalog message.
    pub attr: Option<&'a str>,
    /// The optional message catalog name.
    pub domain: Option<&'a str>,
    /// Optional wording context for the localizer.
    pub context: Option<&'a str>,
    /// The explicit plural count as an integer or a finite floating-point value.
    pub plural: Option<&'a UiValue>,
    pub(crate) names: &'a [SmolStr],
    pub(crate) values: &'a [UiValue],
}

impl<'a> L10nRequest<'a> {
    /// Iterates over named arguments. Missing paths evaluate to `Null`.
    pub fn args(&self) -> impl ExactSizeIterator<Item = (&'a str, &'a UiValue)> + '_ {
        self.names.iter().map(SmolStr::as_str).zip(self.values)
    }
}

/// Locale metadata and message formatting supplied by the host.
pub trait Localizer: Send + Sync {
    /// Changes when the active locale or its message data changes.
    fn revision(&self) -> u64;

    /// Returns the active BCP 47 language tag.
    fn locale(&self) -> &str;

    /// Returns the current base direction of localized text.
    fn direction(&self) -> Direction;

    /// Formats into an empty, reusable buffer. Returns `false` to use the fallback.
    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool;

    /// Formats an inline-aware message in translator-selected order.
    fn format_inline(
        &self,
        _req: &L10nRequest<'_>,
        _names: &[SmolStr],
        _out: &mut Vec<LocalizedPart>,
    ) -> bool {
        false
    }

    /// Resolves a prompt from the input profile captured for this evaluation.
    fn input_prompt(&self, _action: &str, _family: &str, _engaged: bool) -> Option<InputPrompt> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// One formatted fragment of a localized rich-text message.
pub enum LocalizedPart {
    /// Text fragment to shape in the current run.
    Text(SmolStr),
    /// Name of an inline placeholder to place in the run.
    Inline(SmolStr),
}

#[derive(Debug, Clone, PartialEq)]
/// Size and alternate text of an injected input prompt.
pub struct InputPrompt {
    /// Logical width reserved for the prompt.
    pub width: f32,
    /// Logical height reserved for the prompt.
    pub height: f32,
    /// Accessible text describing the prompt.
    pub alt: SmolStr,
}

/// Resolves a BCP 47 language tag to its document direction. An explicit script wins.
pub fn document_direction(locale: Option<&str>) -> Direction {
    let mut subtags = locale.unwrap_or_default().split(['-', '_']);
    let language = subtags.next().unwrap_or_default();
    let script = subtags
        .find(|part| part.len() != 3 || !part.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .filter(|part| part.len() == 4 && part.bytes().all(|byte| byte.is_ascii_alphabetic()));
    let rtl = match script {
        Some(script) => ["Arab", "Hebr", "Syrc", "Thaa", "Nkoo", "Adlm", "Rohg"]
            .iter()
            .any(|name| name.eq_ignore_ascii_case(script)),
        None => ["ar", "dv", "fa", "he", "iw", "ps", "sd", "ug", "ur", "yi"]
            .iter()
            .any(|name| name.eq_ignore_ascii_case(language)),
    };
    if rtl { Direction::Rtl } else { Direction::Ltr }
}

/// Adapts a message catalog for expansion and bidirectional layout tests.
pub struct PseudoLocalizer {
    source: Box<dyn Localizer>,
    direction: Direction,
}

impl std::fmt::Debug for PseudoLocalizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PseudoLocalizer")
            .field("direction", &self.direction)
            .finish_non_exhaustive()
    }
}

impl PseudoLocalizer {
    /// Wraps a catalog with the host's current base text direction.
    pub fn new(source: impl Localizer + 'static, direction: Direction) -> Self {
        Self {
            source: Box::new(source),
            direction,
        }
    }

    /// Accents ASCII letters, pads the visible text by 35% rounded up, and adds delimiters.
    /// RTL mode uses Unicode bidi overrides to mirror each paragraph at display time.
    pub fn transform(text: &str, direction: Direction) -> String {
        let mut output = String::new();
        Self::write(text, direction, &mut output);
        output
    }

    fn write(text: &str, direction: Direction, out: &mut String) {
        if text.is_empty() {
            return;
        }
        const LOWER: [char; 26] = [
            'å', 'ƀ', 'ç', 'ð', 'é', 'ƒ', 'ĝ', 'ĥ', 'î', 'ĵ', 'ķ', 'ļ', 'ɱ', 'ñ', 'ö', 'þ', 'ɋ',
            'ŕ', 'š', 'ţ', 'û', 'ṽ', 'ŵ', 'ẋ', 'ý', 'ž',
        ];
        const UPPER: [char; 26] = [
            'Å', 'Ɓ', 'Ç', 'Ð', 'É', 'Ƒ', 'Ĝ', 'Ħ', 'Î', 'Ĵ', 'Ķ', 'Ļ', 'Ṁ', 'Ñ', 'Ö', 'Þ', 'Ɋ',
            'Ŕ', 'Š', 'Ţ', 'Û', 'Ṽ', 'Ŵ', 'Ẋ', 'Ý', 'Ž',
        ];
        let visible = text.chars().filter(|ch| !ch.is_control()).count();
        let padding = visible.saturating_mul(35).div_ceil(100);
        let rtl = direction == Direction::Rtl;

        out.push('[');
        if rtl {
            out.push('\u{202e}');
        }
        for ch in text.chars() {
            if rtl && matches!(ch, '\n' | '\r' | '\u{2029}') {
                out.extend(['\u{202c}', ch, '\u{202e}']);
                continue;
            }
            out.push(match ch {
                'a'..='z' => LOWER[ch as usize - 'a' as usize],
                'A'..='Z' => UPPER[ch as usize - 'A' as usize],
                _ => ch,
            });
        }
        out.extend(std::iter::repeat_n('~', padding));
        if rtl {
            out.push('\u{202c}');
        }
        out.push(']');
    }
}

impl Localizer for PseudoLocalizer {
    fn revision(&self) -> u64 {
        self.source.revision()
    }

    fn locale(&self) -> &str {
        match self.direction {
            Direction::Ltr => "en-XA",
            Direction::Rtl => "ar-XB",
        }
    }

    fn direction(&self) -> Direction {
        self.direction
    }

    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
        let mut text = String::new();
        if !self.source.format(req, &mut text) {
            return false;
        }
        Self::write(&text, self.direction, out);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_direction_respects_the_explicit_script() {
        for (tag, expected) in [
            (None, Direction::Ltr),
            (Some("AR-eg"), Direction::Rtl),
            (Some("ar_Latn_EG"), Direction::Ltr),
            (Some("pa-Arab-PK"), Direction::Rtl),
            (Some("en-US"), Direction::Ltr),
        ] {
            assert_eq!(document_direction(tag), expected);
        }
    }

    #[test]
    fn pseudo_text_expands_visible_characters_by_35_percent() {
        let localized = PseudoLocalizer::transform("Hello world, friend!", Direction::Ltr);
        let content = localized
            .strip_prefix('[')
            .unwrap()
            .strip_suffix(']')
            .unwrap();
        assert_eq!(content.chars().count(), 27);
        assert!(content.starts_with("Ħéļļö ŵöŕļð, ƒŕîéñð!"));
        assert_eq!(PseudoLocalizer::transform("", Direction::Ltr), "");
    }

    #[test]
    fn mirrored_text_has_a_balanced_bidi_override_for_each_paragraph() {
        assert_eq!(
            PseudoLocalizer::transform("A\nB", Direction::Rtl),
            "[\u{202e}Å\u{202c}\n\u{202e}Ɓ~\u{202c}]"
        );
    }

    #[test]
    fn pseudo_localizer_transforms_formatted_values_and_preserves_lookup_failure() {
        struct Catalog;
        impl Localizer for Catalog {
            fn revision(&self) -> u64 {
                7
            }
            fn locale(&self) -> &str {
                "en-US"
            }
            fn direction(&self) -> Direction {
                Direction::Ltr
            }
            fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
                if req.key != "welcome" {
                    return false;
                }
                let Some(("name", UiValue::Str(name))) = req.args().next() else {
                    return false;
                };
                out.push_str("Hello ");
                out.push_str(name);
                true
            }
        }

        let pseudo = PseudoLocalizer::new(Catalog, Direction::Rtl);
        let mut output = String::new();
        let request = L10nRequest {
            key: "welcome",
            attr: None,
            domain: None,
            context: None,
            plural: None,
            names: &["name".into()],
            values: &["Ada".into()],
        };
        assert_eq!(pseudo.locale(), "ar-XB");
        assert_eq!(pseudo.direction(), Direction::Rtl);
        assert_eq!(pseudo.revision(), 7);
        assert!(pseudo.format(&request, &mut output));
        assert!(output.starts_with("[\u{202e}Ħéļļö Åðå"));
        output.clear();
        assert!(!pseudo.format(
            &L10nRequest {
                key: "missing",
                ..request
            },
            &mut output
        ));
        assert!(output.is_empty());
    }
}
