use icu_properties::{props::Script, script::ScriptWithExtensions};
use parley::{
    FontFamilyName, GenericFamily, RangedBuilder, StyleProperty,
    fontique::{Collection, Language},
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use unicode_segmentation::UnicodeSegmentation;

use super::{Brush, ResolvedTextStyle, TextLayoutCache, TextShaper};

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

#[derive(Default)]
pub(super) struct RegionalFallbacks([FamilyChain; 4]);

impl RegionalFallbacks {
    fn available(
        &mut self,
        locale: CjkLocale,
        fonts: &mut Collection,
        revision: u64,
    ) -> &[SmolStr] {
        let chain = &mut self.0[locale as usize];
        if chain.resolved_revision != Some(revision) {
            chain.available.clear();
            let names = chain.preferred.iter().map(SmolStr::as_str);
            for name in names.chain(locale.defaults().iter().copied()) {
                let Some(family) = fonts.family_by_name(name) else {
                    continue;
                };
                let name = SmolStr::new(family.name());
                if !family.fonts().is_empty() && !chain.available.contains(&name) {
                    chain.available.push(name);
                }
            }
            chain.resolved_revision = Some(revision);
        }
        &chain.available
    }
}

impl TextLayoutCache {
    /// Sets the ordered family names to try before the built-in choices for this region.
    /// Names can be supplied before registration. An empty slice restores the built-in order.
    ///
    /// For CJK graphemes the shaper inserts these families at the first `sans-serif` in
    /// the authored stack, or after the authored stack if it has no `sans-serif`.
    /// Other graphemes use the original stack in the same paragraph.
    pub fn set_fallback_families(&mut self, locale: CjkLocale, families: &[&str]) {
        let preferred = &mut self.shaper.fallbacks.0[locale as usize].preferred;
        if preferred
            .iter()
            .map(SmolStr::as_str)
            .eq(families.iter().copied())
        {
            return;
        }
        preferred.clear();
        preferred.extend(families.iter().copied().map(SmolStr::new));
        self.shaper.bump_font_revision();
    }

    /// Lists the available regional families in shaping order. Aliases resolve to one family.
    pub fn fallback_families(&mut self, locale: CjkLocale) -> impl ExactSizeIterator<Item = &str> {
        let shaper = &mut self.shaper;
        shaper
            .fallbacks
            .available(locale, &mut shaper.fonts.collection, shaper.font_db_rev)
            .iter()
            .map(SmolStr::as_str)
    }
}

impl TextShaper {
    pub(super) fn font_builder<'a>(
        &'a mut self,
        text: &'a str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
        quantize: bool,
    ) -> RangedBuilder<'a, Brush> {
        let language = style.locale.and_then(|tag| tag.parse::<Language>().ok());
        let available = match language.and_then(CjkLocale::from_language) {
            Some(locale) if !text.is_ascii() => {
                self.fallbacks
                    .available(locale, &mut self.fonts.collection, self.font_db_rev)
            }
            _ => &[],
        };
        let mut builder = self
            .scratch
            .ranged_builder(&mut self.fonts, text, scale, quantize);
        let authored = style.font_family.as_str();
        builder.push_default(StyleProperty::Locale(language));
        builder.push_default(StyleProperty::FontFamily(authored.into()));
        if !available.is_empty() {
            apply_regional_families(&mut builder, text, authored, available);
        }
        builder
    }
}

fn apply_regional_families(
    builder: &mut RangedBuilder<'_, Brush>,
    text: &str,
    authored: &str,
    available: &[SmolStr],
) {
    // Fontique tries every family in a generic before consulting its script fallback map.
    // Amortize family resolution across contiguous CJK graphemes, including their selectors.
    let mut families: SmallVec<[_; 8]> = FontFamilyName::parse_css_list(authored)
        .map_while(Result::ok)
        .collect();
    let slot = families
        .iter()
        .position(|name| *name == FontFamilyName::Generic(GenericFamily::SansSerif))
        .unwrap_or(families.len());
    families.insert_many(
        slot,
        available.iter().map(|name| FontFamilyName::named(name)),
    );

    let mut graphemes = text.grapheme_indices(true);
    while let Some((start, _)) = graphemes.find(|(_, g)| is_cjk_grapheme(g)) {
        let end = graphemes
            .find(|(_, g)| !is_cjk_grapheme(g))
            .map_or(text.len(), |(i, _)| i);
        builder.push(
            StyleProperty::FontFamily(families.as_slice().into()),
            start..end,
        );
    }
}

/// Keep selectors and combining marks with the base that requested the regional font.
fn is_cjk_grapheme(grapheme: &str) -> bool {
    grapheme.chars().next().is_some_and(|ch| {
        !ch.is_ascii()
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
