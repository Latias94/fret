use std::ops::Range;

use parley::{
    FontFeature, FontFeatures, RangedBuilder, StyleProperty,
    fontique::{FamilyInfo, QueryFont, SourceCache},
    setting::Tag,
};
use smallvec::SmallVec;

use super::{Brush, StyleBudget, TextLayout};
use crate::text::{FontFeatureSettings, ResolvedTextStyle};

const TABULAR_NUMS: [u8; 4] = *b"tnum";
type Features = SmallVec<[FontFeature; 2]>;

pub(super) struct FeatureRange {
    pub range: Range<usize>,
    global: Features,
    local: Option<LocalFeatures>,
}

struct LocalFeatures {
    settings: Features,
    primary: QueryFont,
    family: FamilyInfo,
    seen: SmallVec<[((u64, u32), bool); 4]>,
    excluded: SmallVec<[Range<usize>; 4]>,
}

impl FeatureRange {
    pub(super) fn new(
        range: Range<usize>,
        overrides: Option<&FontFeatureSettings>,
        style: ResolvedTextStyle<'_>,
        primary: impl FnOnce() -> Option<(QueryFont, FamilyInfo)>,
    ) -> Self {
        let features = overrides.unwrap_or(style.font_features);
        let mut settings: Features = features
            .iter()
            .map(|(tag, value)| FontFeature::new(Tag::new(tag), *value))
            .collect();
        if overrides.is_none()
            && style.tabular_nums
            && !settings
                .iter()
                .any(|feature| feature.tag == Tag::new(&TABULAR_NUMS))
        {
            settings.push(FontFeature::new(Tag::new(&TABULAR_NUMS), 1));
        }
        let scoped = settings
            .iter()
            .any(|feature| family_local(feature.tag.to_bytes()));
        let (global, local) = if scoped {
            let global = settings
                .iter()
                .copied()
                .filter(|feature| !family_local(feature.tag.to_bytes()))
                .collect();
            let local = primary().map(|(primary, family)| LocalFeatures {
                settings,
                primary,
                family,
                seen: SmallVec::new(),
                excluded: SmallVec::new(),
            });
            (global, local)
        } else {
            (settings, None)
        };
        Self {
            range,
            global,
            local,
        }
    }

    pub(super) fn apply(&self, builder: &mut RangedBuilder<'_, Brush>, budget: &mut StyleBudget) {
        let settings = self.local.as_ref().map_or(&self.global, |l| &l.settings);
        if !settings.is_empty() {
            budget.push(
                builder,
                StyleProperty::FontFeatures(FontFeatures::from(settings.as_slice())),
                self.range.clone(),
            );
        }
        if let Some(local) = &self.local {
            for range in &local.excluded {
                budget.push(
                    builder,
                    StyleProperty::FontFeatures(FontFeatures::from(self.global.as_slice())),
                    range.clone(),
                );
            }
        }
    }
}

fn family_local(tag: [u8; 4]) -> bool {
    matches!(&tag[..2], b"cv" | b"ss") && tag[2..].iter().all(u8::is_ascii_digit)
}

pub(super) fn exclude_fallbacks(
    layout: &mut TextLayout,
    scopes: &mut [FeatureRange],
    sources: &mut SourceCache,
) -> bool {
    if !scopes.iter().any(|scope| scope.local.is_some()) {
        return false;
    }
    layout.break_all_lines(None);
    let mut excluded = false;
    for run in layout.lines().flat_map(|line| line.runs()) {
        let font = run.font();
        let face = (font.data.id(), font.index);
        let range = run.text_range();
        let first = scopes.partition_point(|scope| scope.range.end <= range.start);
        for scope in scopes[first..]
            .iter_mut()
            .take_while(|scope| scope.range.start < range.end)
        {
            let Some(local) = &mut scope.local else {
                continue;
            };
            if face == (local.primary.blob.id(), local.primary.index) {
                continue;
            }
            let same_family =
                if let Some((_, same)) = local.seen.iter().find(|(key, _)| *key == face) {
                    *same
                } else {
                    let same = local.family.fonts().iter().any(|info| {
                        info.index() == face.1
                            && info
                                .load(Some(sources))
                                .is_some_and(|blob| blob.id() == face.0)
                    });
                    local.seen.push((face, same));
                    same
                };
            if !same_family {
                let range = range.start.max(scope.range.start)..range.end.min(scope.range.end);
                if !range.is_empty() {
                    local.excluded.push(range);
                    excluded = true;
                }
            }
        }
    }
    excluded
}
