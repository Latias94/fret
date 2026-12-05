use icu_properties::{props::Script, script::ScriptWithExtensions};
use parley::{
    FontFamilyName, FontWidth, GenericFamily, RangedBuilder, StyleProperty,
    fontique::{Attributes, Collection, FamilyInfo, Language, QueryFamily, QueryFont},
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

impl TextShaper {
    pub(super) fn primary_family(
        &mut self,
        style: ResolvedTextStyle<'_>,
    ) -> Option<(QueryFont, FamilyInfo)> {
        let fonts = &mut self.fonts;
        let general =
            self.fallbacks
                .general
                .available(&[], &mut fonts.collection, self.font_db_rev);
        let (families, _) = base_families(style.font_family, general);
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
            query.first_available_font()?
        };
        let family = fonts.collection.family(primary.family.0)?;
        Some((primary, family))
    }

    pub(super) fn font_builder<'a>(
        &'a mut self,
        text: &'a str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
        quantize: bool,
    ) -> RangedBuilder<'a, Brush> {
        let language = style.locale.and_then(|tag| tag.parse::<Language>().ok());
        let general =
            self.fallbacks
                .general
                .available(&[], &mut self.fonts.collection, self.font_db_rev);
        let regional = match language.and_then(CjkLocale::from_language) {
            Some(locale) if !text.is_ascii() => self.fallbacks.regional[locale as usize].available(
                locale.defaults(),
                &mut self.fonts.collection,
                self.font_db_rev,
            ),
            _ => &[],
        };
        let mut builder = self
            .scratch
            .ranged_builder(&mut self.fonts, text, scale, quantize);
        let authored = style.font_family.as_str();
        builder.push_default(StyleProperty::Locale(language));
        if general.is_empty() && regional.is_empty() {
            builder.push_default(StyleProperty::FontFamily(authored.into()));
            return builder;
        }
        let (mut families, general_slot) = base_families(authored, general);
        builder.push_default(StyleProperty::FontFamily(families.as_slice().into()));
        if !regional.is_empty() {
            let regional_slot = families[..general_slot]
                .iter()
                .position(|name| {
                    matches!(
                        name,
                        FontFamilyName::Generic(
                            GenericFamily::UiMonospace | GenericFamily::Monospace
                        )
                    )
                })
                .unwrap_or(general_slot);
            families.insert_many(
                regional_slot,
                regional.iter().map(|name| FontFamilyName::named(name)),
            );
            apply_regional_families(&mut builder, text, &families);
        }
        builder
    }
}

fn base_families<'a>(
    authored: &'a str,
    general: &'a [SmolStr],
) -> (SmallVec<[FontFamilyName<'a>; 8]>, usize) {
    let mut families: SmallVec<[_; 8]> = FontFamilyName::parse_css_list(authored)
        .map_while(Result::ok)
        .collect();
    let general_slot = families
        .iter()
        .position(|name| {
            matches!(
                name,
                FontFamilyName::Generic(
                    GenericFamily::SansSerif | GenericFamily::SystemUi | GenericFamily::UiSansSerif
                )
            )
        })
        .unwrap_or(families.len());
    families.insert_many(
        general_slot,
        general.iter().map(|name| FontFamilyName::named(name)),
    );
    (families, general_slot)
}

fn apply_regional_families(
    builder: &mut RangedBuilder<'_, Brush>,
    text: &str,
    families: &[FontFamilyName<'_>],
) {
    let mut graphemes = text.grapheme_indices(true);
    while let Some((start, _)) = graphemes.find(|(_, g)| is_cjk_grapheme(g)) {
        let end = graphemes
            .find(|(_, g)| !is_cjk_grapheme(g))
            .map_or(text.len(), |(i, _)| i);
        builder.push(StyleProperty::FontFamily(families.into()), start..end);
    }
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
