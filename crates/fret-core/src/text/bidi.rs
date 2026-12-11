//! Display-only directional isolates for literals in right-to-left paragraphs.

use std::{iter::once, ops::Range};

use icu_properties::{
    CodePointMapData,
    props::{BidiClass, GeneralCategory, GeneralCategoryGroup},
};
use parley::{Affinity, BaseDirection};
use unicode_segmentation::GraphemeCursor;

use super::TextDirection;

const LRI: char = '\u{2066}';
const PDI: char = '\u{2069}';
const CONTROL_BYTES: usize = LRI.len_utf8(); // PDI has the same UTF-8 length.

/// Byte offsets immediately before an inserted LRI or PDI.
#[derive(Debug)]
struct Insertion {
    source: usize,
    display: usize,
}

#[derive(Debug)]
pub(super) struct BidiMap {
    text: String,
    insertions: Vec<Insertion>,
    base_direction: BaseDirection,
}

impl BidiMap {
    /// `Auto` uses the first strong character outside authored isolates in each paragraph.
    /// An unresolved `Inherit` uses the same rule. `None` means identity in both directions.
    ///
    /// Nonempty overrides replace automatic detection. Supply sorted, disjoint, nonempty
    /// half-open source ranges on UTF-8 boundaries. Invalid input yields the identity map.
    /// Adjacent ranges keep separate isolates. Authored isolates and paragraph breaks split a range.
    pub(super) fn for_text(
        text: &str,
        direction: TextDirection,
        overrides: &[Range<usize>],
    ) -> Option<Self> {
        if direction == TextDirection::Ltr || (direction != TextDirection::Rtl && text.is_ascii()) {
            return None;
        }
        let mut previous_end = 0;
        for range in overrides {
            if range.start < previous_end || text.get(range.clone()).is_none_or(str::is_empty) {
                return None;
            }
            previous_end = range.end;
        }

        let mut insertions = Vec::new();
        let mut isolate = |range: Range<usize>| {
            for source in [range.start, range.end] {
                insertions.push(Insertion {
                    source,
                    display: source + insertions.len() * CONTROL_BYTES,
                });
            }
        };
        let mut base_direction = None;
        let mut start = 0;
        let breaks = text.match_indices(is_paragraph_break);
        for (end, separator) in breaks.chain(once((text.len(), ""))) {
            let paragraph = &text[start..end];
            let paragraph_direction = if direction == TextDirection::Rtl {
                Some(BaseDirection::Rtl)
            } else {
                first_strong_direction(paragraph)
            };
            base_direction = base_direction.or(paragraph_direction);
            if paragraph_direction == Some(BaseDirection::Rtl) {
                for open in outside_isolates(paragraph) {
                    let open = start + open.start..start + open.end;
                    if overrides.is_empty() {
                        automatic_ranges(&text[open.clone()], |range| {
                            isolate(open.start + range.start..open.start + range.end);
                        });
                    } else {
                        let first = overrides.partition_point(|r| r.end <= open.start);
                        for r in overrides[first..].iter().take_while(|r| r.start < open.end) {
                            isolate(r.start.max(open.start)..r.end.min(open.end));
                        }
                    }
                }
            }
            start = end + separator.len();
        }

        if insertions.is_empty() {
            return None;
        }
        let mut display = String::with_capacity(text.len() + insertions.len() * CONTROL_BYTES);
        let mut copied = 0;
        for (index, mark) in insertions.iter().enumerate() {
            display.push_str(&text[copied..mark.source]);
            display.push(if index % 2 == 0 { LRI } else { PDI });
            copied = mark.source;
        }
        display.push_str(&text[copied..]);
        Some(Self {
            text: display,
            insertions,
            base_direction: base_direction.unwrap_or(BaseDirection::Ltr),
        })
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// Parley accepts one base direction per layout. Resolve it from the source because
    /// the first strong character may now be hidden inside a synthetic isolate.
    pub(super) fn base_direction(&self) -> BaseDirection {
        self.base_direction
    }

    /// Upstream stays with the preceding source byte, downstream with the following one.
    /// At a shared boundary this skips both the closing PDI and the next opening LRI.
    /// Offsets past the source end are clamped before applying affinity.
    pub(super) fn display_byte(&self, source: usize, affinity: Affinity) -> usize {
        let source = source.min(self.text.len() - self.insertions.len() * CONTROL_BYTES);
        let before = self.insertions.partition_point(|mark| match affinity {
            Affinity::Upstream => mark.source < source,
            Affinity::Downstream => mark.source <= source,
        });
        source + before * CONTROL_BYTES
    }

    /// Both edges and every interior byte of an inserted control map to its source boundary.
    /// Copied bytes retain their offset within each span, including within a UTF-8 scalar.
    /// Offsets past the display end map to the source end.
    pub(super) fn source_byte(&self, display: usize) -> usize {
        let display = display.min(self.text.len());
        let before = self
            .insertions
            .partition_point(|mark| mark.display < display);
        let Some(last) = self.insertions[..before].last() else {
            return display;
        };
        last.source + display.saturating_sub(last.display + CONTROL_BYTES)
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        size_of::<Self>()
            + self.text.capacity()
            + self.insertions.capacity() * size_of::<Insertion>()
    }
}

fn is_paragraph_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2029}'
    )
}

pub(super) fn paragraph_direction_at(
    text: &str,
    caret: usize,
    direction: TextDirection,
) -> BaseDirection {
    match direction {
        TextDirection::Rtl => BaseDirection::Rtl,
        TextDirection::Ltr => BaseDirection::Ltr,
        _ if text.is_ascii() => BaseDirection::Ltr,
        _ => {
            let before_break = text[..caret]
                .rsplit(is_paragraph_break)
                .next()
                .unwrap_or_default()
                .len();
            let after_break = text[caret..]
                .split(is_paragraph_break)
                .next()
                .unwrap_or_default()
                .len();
            first_strong_direction(&text[caret - before_break..caret + after_break])
                .unwrap_or(BaseDirection::Ltr)
        }
    }
}

/// UAX #9 closes unmatched isolate initiators at the paragraph boundary.
fn outside_isolates(paragraph: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut depth = 0usize;
    let mut after = 0;
    paragraph
        .match_indices([LRI, '\u{2067}', '\u{2068}', PDI])
        .chain(once((paragraph.len(), "")))
        .filter_map(move |(byte, marker)| {
            let range = after..byte;
            let outside = depth == 0;
            after = byte + marker.len();
            if marker.starts_with(PDI) {
                depth = depth.saturating_sub(1);
            } else if !marker.is_empty() {
                depth += 1;
            }
            (outside && !range.is_empty()).then_some(range)
        })
}

fn first_strong_direction(paragraph: &str) -> Option<BaseDirection> {
    let classes = CodePointMapData::<BidiClass>::new();
    outside_isolates(paragraph)
        .flat_map(|r| paragraph[r].chars())
        .find_map(|ch| match classes.get(ch) {
            BidiClass::RightToLeft | BidiClass::ArabicLetter => Some(BaseDirection::Rtl),
            BidiClass::LeftToRight => Some(BaseDirection::Ltr),
            _ => None,
        })
}

/// Automatic paths use unquoted filename components. A colon belongs to the
/// token only in a drive prefix, so translated labels can end immediately before a path.
fn automatic_ranges(text: &str, mut emit: impl FnMut(Range<usize>)) {
    let mut isolate = |range: Range<usize>| {
        // In particular, an ASCII digit can be the first scalar of a keycap emoji.
        if [range.start, range.end].into_iter().all(|byte| {
            GraphemeCursor::new(byte, text.len(), true).is_boundary(text, 0) == Ok(true)
        }) {
            emit(range);
        }
    };
    let mut at = 0;
    while let Some(ch) = text[at..].chars().next() {
        let rest = &text[at..];
        if !literal_char(ch) {
            at += ch.len_utf8();
            continue;
        }
        let drive = matches!(rest.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic());
        let body = if drive { &rest[2..] } else { rest };
        let body_end = body.char_indices().find(|&(i, c)| {
            let numeric_comma = c == ','
                && body[..i].ends_with(decimal_digit)
                && body[i + 1..].starts_with(decimal_digit);
            !numeric_comma && !literal_char(c)
        });
        let len = rest.len() - body.len() + body_end.map_or(body.len(), |(i, _)| i);
        let token = &rest[..len];
        // A sentence-final period is common after a literal. Keep dot directory components.
        let trimmed = token.trim_end_matches('.');
        if let Some((head, tail)) = token.split_once(['/', '\\']) {
            let rooted = matches!(head, "." | ".." | "~")
                || head.is_empty() && (!tail.is_empty() || token.len() == text.len());
            if rooted || token.bytes().any(|b| b.is_ascii_alphanumeric()) {
                let dot_dir = matches!(token.rsplit(['/', '\\']).next(), Some("." | ".."));
                let path = if dot_dir { token } else { trimmed };
                isolate(at..at + path.len());
            }
        } else if trimmed.contains(decimal_digit) {
            // RTL prose can meet a signed number without an intervening space. Keep ASCII
            // identifiers intact so digits in names such as `vec3` remain ordinary text.
            let mut start = 0;
            for (end, sep) in trimmed
                .match_indices(|c: char| !c.is_ascii() && !number_char(c))
                .chain(once((trimmed.len(), "")))
            {
                if is_number(&trimmed[start..end]) {
                    isolate(at + start..at + end);
                }
                start = end + sep.len();
            }
        }
        at += len;
    }
}

fn literal_char(ch: char) -> bool {
    match ch {
        '.' | '_' | '~' | '-' | '+' | '%' | '@' | '/' | '\\' => true,
        '\u{2212}' | '\u{66a}'..='\u{66c}' => true,
        c if c.is_ascii() => c.is_ascii_alphanumeric(),
        c => {
            c.is_alphanumeric()
                || GeneralCategoryGroup::Mark
                    .contains(CodePointMapData::<GeneralCategory>::new().get(c))
        }
    }
}

fn number_char(ch: char) -> bool {
    matches!(ch, '\u{2212}' | '\u{66a}'..='\u{66c}') || decimal_digit(ch)
}

fn decimal_digit(ch: char) -> bool {
    if ch.is_ascii() {
        ch.is_ascii_digit()
    } else {
        CodePointMapData::<GeneralCategory>::new().get(ch) == GeneralCategory::DecimalNumber
    }
}

/// Signed integers or decimals, optionally in scientific notation. Arabic-Indic digits
/// and their decimal/group separators are common in the surrounding RTL text.
fn is_number(token: &str) -> bool {
    fn unsigned(s: &str) -> &str {
        s.strip_prefix(['+', '-', '\u{2212}']).unwrap_or(s)
    }
    fn digits(s: &str) -> bool {
        !s.is_empty() && s.chars().all(decimal_digit)
    }
    fn integer(s: &str, decimal: Option<char>) -> bool {
        let Some(separator) = s.chars().find(|ch| matches!(ch, '.' | ',' | '\u{66c}')) else {
            return digits(s);
        };
        if Some(separator) == decimal {
            return false;
        }
        let Some((first, groups)) = s.split_once(separator) else {
            return false;
        };
        digits(first)
            && first.chars().count() <= 3
            && groups
                .split(separator)
                .all(|group| digits(group) && group.chars().count() == 3)
    }
    let mut mantissa = unsigned(token.strip_suffix(['%', '\u{66a}']).unwrap_or(token));
    if let Some((base, exponent)) = mantissa.split_once(['e', 'E']) {
        if !digits(unsigned(exponent)) {
            return false;
        }
        mantissa = base;
    }
    if integer(mantissa, None) {
        return true;
    }
    let Some((index, decimal)) = mantissa
        .char_indices()
        .rfind(|&(_, ch)| matches!(ch, '.' | ',' | '\u{66b}'))
    else {
        return false;
    };
    let whole = &mantissa[..index];
    digits(&mantissa[index + decimal.len_utf8()..])
        && (whole.is_empty() || integer(whole, Some(decimal)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Affinity::{Downstream, Upstream};
    use TextDirection::{Auto, Inherit, Ltr, Rtl};

    #[test]
    fn ordinary_text_keeps_the_identity_map_and_ascii_never_allocates() {
        let allocations = allocation_counter::measure(|| {
            let text = std::hint::black_box("Open C:\\docs\\manual.txt at -12.5");
            for direction in [Auto, Inherit, Ltr] {
                assert!(BidiMap::for_text(text, direction, &[]).is_none());
            }
        });
        assert_eq!(allocations.count_total, 0);

        for text in [
            "",
            "שלום עולם",
            "أهلًا بالعالم",
            "אב/גד",
            "וגם Rust vec3",
            "בד 1\u{fe0f}\u{20e3}",
        ] {
            assert!(BidiMap::for_text(text, Rtl, &[]).is_none(), "{text}");
        }
        for text in [
            "English שלום /tmp -3",
            "١\u{05b0} English +42",
            "\u{200e}א /a",
        ] {
            assert!(BidiMap::for_text(text, Auto, &[]).is_none(), "{text}");
        }
        let text = "שלום /tmp";
        assert!(BidiMap::for_text(text, Ltr, std::slice::from_ref(&(0..text.len()))).is_none());
        for text in ["-12.5", "/", r"C:\tmp"] {
            assert_eq!(
                BidiMap::for_text(text, Rtl, &[]).unwrap().text(),
                format!("{LRI}{text}{PDI}")
            );
        }
    }

    #[test]
    fn common_paths_and_complete_signed_numbers_are_single_isolates() {
        for token in [
            "/var/log/app-2.txt",
            "./assets/icon.svg",
            "../src/",
            "~/lib/..",
            "src/main.rs",
            "/tmp/cafe\u{301}/שלום",
            r"C:\Windows\Fonts\a.ttf",
            "D:/data/a-1.bin",
            r"\\server\share\file.txt",
            r"assets\theme.toml",
            r"C:\",
            "42",
            "+7",
            "-12.50",
            "-.25",
            "−3.5",
            "-1.25e-3",
            "-1,234.50",
            "+12,5%",
            "-1.234,50",
            "−١٬٢٣٤٫٥",
            "−٣٫٥٪",
            "+۴۲",
        ] {
            let source = format!("בד: ({token}), גד");
            let map = BidiMap::for_text(&source, Auto, &[]).unwrap();
            assert_eq!(map.text(), format!("בד: ({LRI}{token}{PDI}), גד"));
        }
        let source = "מספר-12.5 ואז:/tmp/x. مرحبا+٣٫٥";
        let map = BidiMap::for_text(source, Inherit, &[]).unwrap();
        assert_eq!(
            map.text(),
            format!("מספר{LRI}-12.5{PDI} ואז:{LRI}/tmp/x{PDI}. مرحبا{LRI}+٣٫٥{PDI}")
        );
    }

    #[test]
    fn number_delimiters_must_form_consistent_groups() {
        for token in ["1.234.567", "1,234,567", "1.234,5", "1,234.5", "١٬٢٣٤٫٥"] {
            assert!(is_number(token), "{token}");
        }
        for token in [
            "1.234.5",
            "1,234,5",
            "1.234,567٫8",
            "1٬234.567,8",
            "1٫234٫5",
        ] {
            assert!(!is_number(token), "{token}");
        }
        assert!(BidiMap::for_text("בד 1.234.5 גד", Rtl, &[]).is_none());
    }

    #[test]
    fn auto_direction_and_authored_isolates_are_scoped_to_each_paragraph() {
        let source = concat!(
            "Latin /one -1\r\n",
            "\u{2067}אב\u{2069} Latin /two\n",
            "\u{2066}Latin\u{2069} عرب +3 \u{2067}/old \u{2068}-4\u{2069} 5\u{2069} /new\n",
            "בד \u{2066}/open -6\u{2029}\u{061c}-7",
        );
        let expected = source
            .replace("+3", &format!("{LRI}+3{PDI}"))
            .replace("/new", &format!("{LRI}/new{PDI}"))
            .replace("-7", &format!("{LRI}-7{PDI}"));
        let map = BidiMap::for_text(source, Auto, &[]).unwrap();
        assert_eq!(map.text(), expected);
        assert_eq!(map.base_direction(), BaseDirection::Ltr);
        assert!(BidiMap::for_text(map.text(), Auto, &[]).is_none());
    }

    #[test]
    fn overrides_accept_arbitrary_source_bytes_at_scalar_boundaries() {
        let source = "אב /unselected -3: C:\\My [🦀] #é!.txt גד";
        let start = source.find("C:").unwrap();
        let end = source.find(" גד").unwrap();
        let crab = source.find('🦀').unwrap();
        let map = BidiMap::for_text(source, Auto, std::slice::from_ref(&(start..end))).unwrap();
        assert_eq!(
            map.text(),
            format!(
                "{}{LRI}{}{PDI}{}",
                &source[..start],
                &source[start..end],
                &source[end..]
            )
        );
        for invalid in [
            crab + 1..end,
            start..crab + 1,
            end..end,
            end..start,
            start..usize::MAX,
        ] {
            assert!(BidiMap::for_text(source, Auto, std::slice::from_ref(&invalid)).is_none());
        }
        assert!(BidiMap::for_text(source, Auto, &[start..crab + 4, crab..end]).is_none());
        assert!(BidiMap::for_text(source, Auto, &[crab..end, start..crab]).is_none());
    }

    #[test]
    fn explicit_ranges_only_cover_unisolated_parts_of_each_paragraph() {
        let source = "A\u{2067}B\u{2068}C\u{2069}D\u{2069}E\nF";
        let map = BidiMap::for_text(source, Rtl, std::slice::from_ref(&(0..source.len()))).unwrap();
        assert_eq!(
            map.text(),
            format!("{LRI}A{PDI}\u{2067}B\u{2068}C\u{2069}D\u{2069}{LRI}E{PDI}\n{LRI}F{PDI}")
        );
        let c = source.find('C').unwrap();
        assert!(BidiMap::for_text(source, Rtl, std::slice::from_ref(&(c..c + 1))).is_none());
        let authored = source.find('\u{2068}').unwrap();
        let byte = map.display_byte(authored, Downstream);
        assert_eq!(map.source_byte(byte + 1), authored + 1);
    }

    #[test]
    fn affinities_and_reverse_mapping_cover_both_edges_and_every_inserted_byte() {
        let source = "🦀aßx";
        let map = BidiMap::for_text(source, Rtl, &[0..5, 5..source.len()]).unwrap();
        assert_eq!(map.text(), format!("{LRI}🦀a{PDI}{LRI}ßx{PDI}"));
        for (byte, before, after) in [(0, 0, 3), (5, 8, 14), (8, 17, 20)] {
            assert_eq!(map.display_byte(byte, Upstream), before);
            assert_eq!(map.display_byte(byte, Downstream), after);
            for display in before..=after {
                assert_eq!(map.source_byte(display), byte);
            }
        }
        for (source_byte, expected) in source.bytes().enumerate() {
            let display = map.display_byte(source_byte, Downstream);
            assert_eq!(map.text().as_bytes()[display], expected);
            assert_eq!(map.source_byte(display), source_byte);
            assert_eq!(map.display_byte(source_byte + 1, Upstream), display + 1);
        }
        assert_eq!(map.display_byte(usize::MAX, Downstream), map.text().len());
        assert_eq!(map.source_byte(usize::MAX), source.len());
        assert!(
            map.estimated_bytes()
                >= size_of::<BidiMap>() + map.text().len() + size_of::<[Insertion; 4]>()
        );
    }
}
