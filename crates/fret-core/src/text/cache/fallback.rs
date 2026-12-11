use std::ops::Range;

use icu_properties::{
    CodePointSetData,
    props::{
        Emoji, EmojiModifier, EmojiModifierBase, EmojiPresentation, ExtendedPictographic, Script,
    },
    script::ScriptWithExtensions,
};
use parley::{
    FontFamilyName, FontWidth, GenericFamily, RangedBuilder, StyleProperty,
    fontique::{
        Attributes, Collection, FamilyInfo, Language, Query, QueryFamily, QueryFont, QueryStatus,
    },
};
use skrifa::{FontRef, Tag};
use smallvec::SmallVec;
use smol_str::SmolStr;
use unicode_segmentation::UnicodeSegmentation;

use super::{Brush, MAX_STYLE_PUSHES, ResolvedTextStyle, StyleBudget, TextLayoutCache, TextShaper};
use crate::text::{
    FontFeatureSettings,
    rich::{LayoutSpan, span_segments},
};

/// Regional forms of Han ideographs requested by the paragraph's BCP 47 language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CjkLocale {
    /// Simplified Chinese, including mainland China and Singapore.
    ZhHans,
    /// Traditional Chinese, including Taiwan, Hong Kong and Macao.
    ZhHant,
    /// Japanese.
    Ja,
    /// Korean.
    Ko,
}

impl CjkLocale {
    fn from_language(language: Language) -> Option<Self> {
        match (language.language(), language.script()) {
            ("zh", Some("Hans")) => Some(Self::ZhHans),
            ("zh", Some("Hant")) => Some(Self::ZhHant),
            ("zh", None | Some("Hani")) => match language.region() {
                Some("TW" | "HK" | "MO") => Some(Self::ZhHant),
                _ => Some(Self::ZhHans),
            },
            ("ja", _) => Some(Self::Ja),
            ("ko", _) => Some(Self::Ko),
            _ => None,
        }
    }

    fn defaults(self) -> &'static [&'static str] {
        match self {
            Self::ZhHans => &[
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "Source Han Sans SC",
                "Source Han Sans CN",
                "PingFang SC",
                "Microsoft YaHei UI",
                "Microsoft YaHei",
                "SimHei",
            ],
            Self::ZhHant => &[
                "Noto Sans CJK TC",
                "Noto Sans TC",
                "Source Han Sans TC",
                "Source Han Sans TW",
                "PingFang TC",
                "Microsoft JhengHei UI",
                "Microsoft JhengHei",
                "Noto Sans CJK HK",
                "Noto Sans HK",
                "Source Han Sans HK",
                "PingFang HK",
            ],
            Self::Ja => &[
                "Noto Sans CJK JP",
                "Noto Sans JP",
                "Source Han Sans",
                "Source Han Sans JP",
                "Hiragino Sans",
                "Hiragino Kaku Gothic ProN",
                "Yu Gothic UI",
                "Yu Gothic",
                "Meiryo",
            ],
            Self::Ko => &[
                "Noto Sans CJK KR",
                "Noto Sans KR",
                "Source Han Sans K",
                "Source Han Sans KR",
                "Apple SD Gothic Neo",
                "Malgun Gothic",
                "NanumGothic",
            ],
        }
    }
}

#[derive(Default)]
struct FamilyChain {
    preferred: Vec<SmolStr>,
    available: Vec<SmolStr>,
    resolved_revision: Option<u64>,
}

impl FamilyChain {
    fn set_preferred(&mut self, families: &[&str]) -> bool {
        if self
            .preferred
            .iter()
            .map(SmolStr::as_str)
            .eq(families.iter().copied())
        {
            return false;
        }
        self.preferred.clear();
        self.preferred
            .extend(families.iter().copied().map(SmolStr::new));
        true
    }

    fn available(
        &mut self,
        defaults: &[&str],
        fonts: &mut Collection,
        revision: u64,
    ) -> &[SmolStr] {
        if self.resolved_revision != Some(revision) {
            self.available.clear();
            let names = self.preferred.iter().map(SmolStr::as_str);
            for name in names.chain(defaults.iter().copied()) {
                let Some(family) = fonts.family_by_name(name) else {
                    continue;
                };
                let name = SmolStr::new(family.name());
                if !family.fonts().is_empty() && !self.available.contains(&name) {
                    self.available.push(name);
                }
            }
            self.resolved_revision = Some(revision);
        }
        &self.available
    }
}

#[derive(Default)]
pub(super) struct FontFallbacks {
    regional: [FamilyChain; 4],
    general: FamilyChain,
    routes: RouteRanges,
}

impl TextLayoutCache {
    /// Sets the ordered family names to try before the built-in choices for this region.
    /// Names can be supplied before registration. An empty slice restores the built-in order.
    ///
    /// For CJK graphemes these names take precedence over the general fallback stack.
    pub fn set_fallback_families(&mut self, locale: CjkLocale, families: &[&str]) {
        if self.shaper.fallbacks.regional[locale as usize].set_preferred(families) {
            self.shaper.bump_font_revision();
        }
    }

    /// Lists the available regional families in shaping order. Aliases resolve to one family.
    pub fn fallback_families(&mut self, locale: CjkLocale) -> impl ExactSizeIterator<Item = &str> {
        let shaper = &mut self.shaper;
        shaper.fallbacks.regional[locale as usize]
            .available(
                locale.defaults(),
                &mut shaper.fonts.collection,
                shaper.font_db_rev,
            )
            .iter()
            .map(SmolStr::as_str)
    }

    /// Sets the ordered fallback names before the first `sans-serif`, `system-ui`, or
    /// `ui-sans-serif` in the authored font stack, or appends them if none is present.
    /// Names can be set before registration. An empty slice clears the general fallbacks.
    pub fn set_default_fallback_families(&mut self, families: &[&str]) {
        if self.shaper.fallbacks.general.set_preferred(families) {
            self.shaper.bump_font_revision();
        }
    }

    /// Lists the available general fallback names in shaping order.
    pub fn default_fallback_families(&mut self) -> impl ExactSizeIterator<Item = &str> {
        let shaper = &mut self.shaper;
        shaper
            .fallbacks
            .general
            .available(&[], &mut shaper.fonts.collection, shaper.font_db_rev)
            .iter()
            .map(SmolStr::as_str)
    }
}

/// Font family and feature declarations winning over one source interval.
pub(super) struct FontRange<'a> {
    pub range: Range<usize>,
    pub family: Option<&'a str>,
    pub features: Option<&'a FontFeatureSettings>,
}

impl<'a> FontRange<'a> {
    pub(super) fn for_text(len: usize, spans: &[LayoutSpan<'a>]) -> SmallVec<[Self; 4]> {
        let mut ranges = SmallVec::new();
        let mut end = 0;
        let mut push = |range: Range<usize>, family, features| {
            if end < range.start {
                ranges.push(Self {
                    range: end..range.start,
                    family: None,
                    features: None,
                });
            }
            end = range.end;
            ranges.push(Self {
                range,
                family,
                features,
            });
        };
        span_segments(
            spans.iter().map(|span| (span.range.clone(), span)),
            |span| [span.family.is_some(), span.features.is_some()],
            |range, [family, features]| {
                push(
                    range,
                    family.and_then(|span| span.family),
                    features.and_then(|span| span.features),
                )
            },
        );
        if end < len || ranges.is_empty() {
            ranges.push(Self {
                range: end..len,
                family: None,
                features: None,
            });
        }
        ranges
    }
}

impl TextShaper {
    pub(super) fn primary_family(
        &mut self,
        style: ResolvedTextStyle<'_>,
    ) -> Option<(QueryFont, FamilyInfo)> {
        self.first_family(style, None, |query| query.first_available_font())
    }

    pub(super) fn feature_family(
        &mut self,
        style: ResolvedTextStyle<'_>,
        span: Option<&str>,
    ) -> Option<(QueryFont, FamilyInfo)> {
        self.first_family(style, span, |query| {
            let mut primary = None;
            // A Unicode subset can own family-local features even when space uses a fallback.
            query.matches_with(|font| {
                primary = Some(font.clone());
                QueryStatus::Stop
            });
            primary
        })
    }

    fn first_family(
        &mut self,
        style: ResolvedTextStyle<'_>,
        span: Option<&str>,
        select: impl FnOnce(&mut Query<'_>) -> Option<QueryFont>,
    ) -> Option<(QueryFont, FamilyInfo)> {
        let fonts = &mut self.fonts;
        let general =
            self.fallbacks
                .general
                .available(&[], &mut fonts.collection, self.font_db_rev);
        let stack = FallbackStack {
            authored: style.font_family,
            general,
            regional: &[],
        };
        let families = if let Some(span) = span {
            // Family-local settings for an explicit span belong to its authored list.
            parse_families(span).collect()
        } else {
            stack.compose(None, Route::Default)
        };
        let primary = {
            let mut query = fonts.collection.query(&mut fonts.source_cache);
            query.set_families(families.iter().map(|family| match family {
                FontFamilyName::Named(name) => QueryFamily::Named(name),
                FontFamilyName::Generic(generic) => QueryFamily::Generic(*generic),
            }));
            query.set_attributes(Attributes {
                width: FontWidth::from_ratio(style.font_width),
                weight: style.font_weight,
                style: style.font_style,
            });
            select(&mut query)?
        };
        let family = fonts.collection.family(primary.family.0)?;
        Some((primary, family))
    }

    pub(super) fn font_builder<'a>(
        &'a mut self,
        text: &'a str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
        regions: &[FontRange<'_>],
        budget: &mut StyleBudget,
    ) -> RangedBuilder<'a, Brush> {
        let language = style.locale.and_then(|tag| tag.parse::<Language>().ok());
        let routes = &mut self.fallbacks.routes;
        scan_routes(
            routes,
            text,
            language.and_then(CjkLocale::from_language).is_some(),
        );
        let general =
            self.fallbacks
                .general
                .available(&[], &mut self.fonts.collection, self.font_db_rev);
        let regional = match language.and_then(CjkLocale::from_language) {
            Some(locale) if routes.iter().any(|(_, route)| *route == Route::Cjk) => {
                self.fallbacks.regional[locale as usize].available(
                    locale.defaults(),
                    &mut self.fonts.collection,
                    self.font_db_rev,
                )
            }
            _ => &[],
        };
        let stack = FallbackStack {
            authored: style.font_family,
            general,
            regional,
        };
        let mut builder = self
            .scratch
            .ranged_builder(&mut self.fonts, text, scale, true);
        builder.push_default(StyleProperty::Locale(language));
        if general.is_empty() {
            builder.push_default(StyleProperty::FontFamily(stack.authored.into()));
        } else {
            let families = stack.compose(None, Route::Default);
            builder.push_default(StyleProperty::FontFamily(families.as_slice().into()));
        }
        let mut routes = routes.iter().peekable();
        for region in regions {
            if budget.0 == 0 {
                break;
            }
            let mut start = region.range.start;
            while let Some((range, route)) = routes
                .peek()
                .filter(|(range, _)| range.start < region.range.end)
            {
                if start < range.start {
                    stack.push(
                        &mut builder,
                        budget,
                        start..range.start,
                        region.family,
                        Route::Default,
                    );
                }
                start = range.end.min(region.range.end);
                stack.push(
                    &mut builder,
                    budget,
                    range.start.max(region.range.start)..start,
                    region.family,
                    *route,
                );
                if range.end > start {
                    break;
                }
                routes.next();
            }
            stack.push(
                &mut builder,
                budget,
                start..region.range.end,
                region.family,
                Route::Default,
            );
        }
        builder
    }
}

struct FallbackStack<'a> {
    authored: &'a str,
    general: &'a [SmolStr],
    regional: &'a [SmolStr],
}

impl FallbackStack<'_> {
    fn compose<'a>(
        &'a self,
        span: Option<&'a str>,
        route: Route,
    ) -> SmallVec<[FontFamilyName<'a>; 8]> {
        let emoji = FontFamilyName::Generic(GenericFamily::Emoji);
        let general = self.general.iter().map(|name| FontFamilyName::named(name));
        let regional = self.regional.iter().map(|name| FontFamilyName::named(name));
        if let Some(span) = span {
            let mut families: SmallVec<_> = parse_families(span).collect();
            if route == Route::Emoji {
                families.push(emoji);
            } else if route == Route::Cjk {
                families.extend(regional);
            }
            families.extend(general);
            return families;
        }
        let authored: SmallVec<[_; 4]> = parse_families(self.authored).collect();
        let general_slot = authored
            .iter()
            .position(|name| {
                matches!(
                    name,
                    FontFamilyName::Generic(
                        GenericFamily::SansSerif
                            | GenericFamily::SystemUi
                            | GenericFamily::UiSansSerif
                    )
                )
            })
            .unwrap_or(authored.len());
        let mut families = SmallVec::new();
        if route == Route::Emoji {
            families.push(emoji);
        }
        let regional_slot = if route == Route::Cjk {
            authored[..general_slot]
                .iter()
                .position(|name| {
                    matches!(
                        name,
                        FontFamilyName::Generic(
                            GenericFamily::UiMonospace | GenericFamily::Monospace
                        )
                    )
                })
                .unwrap_or(general_slot)
        } else {
            general_slot
        };
        let mut authored = authored.into_iter();
        families.extend(authored.by_ref().take(regional_slot));
        if route == Route::Cjk {
            families.extend(regional);
        }
        families.extend(authored.by_ref().take(general_slot - regional_slot));
        families.extend(general);
        families.extend(authored);
        families
    }

    fn push(
        &self,
        builder: &mut RangedBuilder<'_, Brush>,
        budget: &mut StyleBudget,
        range: Range<usize>,
        family: Option<&str>,
        route: Route,
    ) {
        if budget.0 == 0
            || range.is_empty()
            || (family.is_none()
                && (route == Route::Default || route == Route::Cjk && self.regional.is_empty()))
        {
            return;
        }
        let families = self.compose(family, route);
        budget.push(
            builder,
            StyleProperty::FontFamily(families.as_slice().into()),
            range,
        );
    }
}

fn parse_families(list: &str) -> impl Iterator<Item = FontFamilyName<'_>> {
    FontFamilyName::parse_css_list(list).map_while(Result::ok)
}

pub(super) fn color_font(font: &FontRef<'_>) -> bool {
    [b"COLR", b"CBDT", b"sbix"]
        .into_iter()
        .any(|tag| font.table_data(Tag::new(tag)).is_some())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Default,
    Cjk,
    Emoji,
}

type RouteRanges = SmallVec<[(Range<usize>, Route); 8]>;

// Keep part of the style table available for authored spans, including explicit
// family ranges that can straddle both sides of an automatic route.
const MAX_AUTO_ROUTES: usize = MAX_STYLE_PUSHES / 2;

fn scan_routes(out: &mut RouteRanges, text: &str, regional: bool) {
    out.clear();
    let mut cursor = 0;
    while let Some(next) = non_ascii(&text.as_bytes()[cursor..]) {
        let non_ascii = cursor + next;
        // Include the preceding ASCII base of a selector, combining mark or keycap.
        let start = non_ascii - usize::from(non_ascii > cursor);
        for (offset, grapheme) in text[start..].grapheme_indices(true) {
            let byte = start + offset;
            cursor = byte + grapheme.len();
            if grapheme.is_ascii() {
                if byte >= non_ascii {
                    break;
                }
                continue;
            }
            let route = if emoji(grapheme) {
                Route::Emoji
            } else if regional && is_cjk_grapheme(grapheme) {
                Route::Cjk
            } else {
                continue;
            };
            if let Some((range, last)) = out.last_mut()
                && range.end == byte
                && *last == route
            {
                range.end = cursor;
            } else {
                if out.len() == MAX_AUTO_ROUTES {
                    return;
                }
                out.push((byte..cursor, route));
            }
        }
    }
}

fn non_ascii(bytes: &[u8]) -> Option<usize> {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (index, &chunk) in chunks.iter().enumerate() {
        let high = u64::from_le_bytes(chunk) & HIGH_BITS;
        if high != 0 {
            return Some(index * 8 + high.trailing_zeros() as usize / 8);
        }
    }
    tail.iter()
        .position(|byte| !byte.is_ascii())
        .map(|index| chunks.len() * 8 + index)
}

fn emoji(grapheme: &str) -> bool {
    let mut chars = grapheme.chars();
    let Some(base) = chars.next() else {
        return false;
    };
    if !CodePointSetData::new::<Emoji>().contains(base) || grapheme.contains('\u{fe0e}') {
        return false;
    }
    let rest = chars.as_str();
    if CodePointSetData::new::<EmojiPresentation>().contains(base) || rest.starts_with('\u{fe0f}') {
        return true;
    }
    if matches!(base, '0'..='9' | '#' | '*') {
        return rest == "\u{20e3}";
    }
    if CodePointSetData::new::<EmojiModifierBase>().contains(base)
        && chars
            .next()
            .is_some_and(|ch| CodePointSetData::new::<EmojiModifier>().contains(ch))
    {
        return true;
    }
    grapheme.contains('\u{200d}')
        && grapheme.split('\u{200d}').all(|part| {
            let mut chars = part.chars();
            chars.next().is_some_and(|ch| {
                CodePointSetData::new::<Emoji>().contains(ch)
                    && CodePointSetData::new::<ExtendedPictographic>().contains(ch)
            }) && chars
                .all(|ch| ch == '\u{fe0f}' || CodePointSetData::new::<EmojiModifier>().contains(ch))
        })
}

/// Keep selectors and combining marks with the base that requested the regional font.
fn is_cjk_grapheme(grapheme: &str) -> bool {
    grapheme.chars().next().is_some_and(|ch| {
        matches!(ch, '\u{3000}'..='\u{303f}' | '\u{ff01}'..='\u{ff60}' | '\u{fe30}'..='\u{fe4f}')
            || !ch.is_ascii()
                && ScriptWithExtensions::new()
                    .get_script_extensions_val(ch)
                    .iter()
                    .any(|script| {
                        matches!(
                            script,
                            Script::Han
                                | Script::Hiragana
                                | Script::Katakana
                                | Script::Hangul
                                | Script::Bopomofo
                        )
                    })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes(text: &str, regional: bool) -> RouteRanges {
        let mut out = RouteRanges::new();
        scan_routes(&mut out, text, regional);
        out
    }

    #[test]
    fn incomplete_keycaps_and_joiners_keep_text_presentation() {
        for text in ["1\u{200d}", "#\u{200d}", "☺\u{200d}", "☺\u{20e3}"] {
            assert!(routes(text, false).is_empty(), "{text:?}");
        }
        for text in ["1\u{fe0f}", "1\u{20e3}", "#\u{fe0f}\u{20e3}", "☺‍🚀"] {
            assert_eq!(
                routes(text, false).as_slice(),
                &[(0..text.len(), Route::Emoji)]
            );
        }
    }

    #[test]
    fn separated_emoji_routes_leave_headroom_for_parleys_style_table() {
        let text = "a😀".repeat(usize::from(u16::MAX) + 2);
        let ranges = routes(&text, false);
        assert_eq!(ranges.len(), MAX_AUTO_ROUTES);
        assert!(2 * ranges.len() < MAX_STYLE_PUSHES + 1);
        assert_eq!(ranges[0], (1..5, Route::Emoji));
        assert!(ranges.last().unwrap().0.end < text.len());
    }

    #[test]
    fn swar_routes_match_a_full_unicode_grapheme_scan_across_word_boundaries() {
        for prefix in 0..24 {
            let text = format!(
                "{}#\u{fe0f}\u{20e3} abc\r\n😀\u{fe0e}👩‍🚀一丁 Ａ漢 7\u{301}🇯🇵",
                "a".repeat(prefix)
            );
            let routed = routes(&text, true);
            let full_scan = text.grapheme_indices(true).filter_map(|(start, grapheme)| {
                let route = if emoji(grapheme) {
                    Route::Emoji
                } else if is_cjk_grapheme(grapheme) {
                    Route::Cjk
                } else {
                    return None;
                };
                Some((start..start + grapheme.len(), route))
            });
            for byte in 0..text.len() {
                let actual = routed
                    .iter()
                    .find(|(range, _)| range.contains(&byte))
                    .map(|(_, route)| *route);
                let expected = full_scan
                    .clone()
                    .find(|(range, _)| range.contains(&byte))
                    .map(|(_, route)| route);
                assert_eq!(actual, expected, "prefix={prefix} byte={byte}");
            }
        }
        assert!(routes("an entirely ASCII paragraph", true).is_empty());
        assert_eq!(routes("abc☺\u{fe0e}", false).len(), 0);
        assert_eq!(
            routes("abc☺\u{fe0f}", false).as_slice(),
            &[(3..9, Route::Emoji)]
        );
    }
}
