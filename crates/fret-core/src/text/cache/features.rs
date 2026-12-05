use std::ops::Range;

use parley::{
    FontFeature, FontFeatures, RangedBuilder, StyleProperty,
    fontique::{FamilyInfo, QueryFont, SourceCache},
    setting::Tag,
};
use smallvec::SmallVec;

use super::{Brush, ResolvedTextStyle, TextLayout};

const TABULAR_NUMS: [u8; 4] = *b"tnum";
type Features = SmallVec<[FontFeature; 2]>;
pub(super) type Exclusions = SmallVec<[Range<usize>; 4]>;

pub(super) struct FeatureSettings {
    global: Features,
    primary: Features,
    scoped: bool,
}

impl FeatureSettings {
    pub(super) fn new(style: ResolvedTextStyle<'_>) -> Self {
        let mut primary = Features::new();
        let mut scoped = false;
        for (tag, value) in style.font_features {
            primary.push(FontFeature::new(Tag::new(tag), *value));
            scoped |= family_local(*tag);
        }
        if style.tabular_nums
            && !primary
                .iter()
                .any(|feature| feature.tag == Tag::new(&TABULAR_NUMS))
        {
            primary.push(FontFeature::new(Tag::new(&TABULAR_NUMS), 1));
        }
        let global = if scoped {
            primary
                .iter()
                .copied()
                .filter(|feature| !family_local(feature.tag.to_bytes()))
                .collect()
        } else {
            Features::new()
        };
        Self {
            global,
            primary,
            scoped,
        }
    }

    pub(super) fn is_scoped(&self) -> bool {
        self.scoped
    }

    pub(super) fn apply(
        &self,
        builder: &mut RangedBuilder<'_, Brush>,
        primary_resolved: bool,
        excluded: &[Range<usize>],
    ) {
        let defaults = if self.scoped && !primary_resolved {
            &self.global
        } else {
            &self.primary
        };
        if !defaults.is_empty() {
            builder.push_default(FontFeatures::from(defaults.as_slice()));
        }
        for range in excluded {
            builder.push(
                StyleProperty::FontFeatures(FontFeatures::from(self.global.as_slice())),
                range.clone(),
            );
        }
    }
}

fn family_local(tag: [u8; 4]) -> bool {
    matches!(&tag[..2], b"cv" | b"ss") && tag[2..].iter().all(u8::is_ascii_digit)
}

pub(super) fn fallback_ranges(
    layout: &TextLayout,
    (primary, family): &(QueryFont, FamilyInfo),
    sources: &mut SourceCache,
) -> Exclusions {
    let primary_face = (primary.blob.id(), primary.index);
    let mut seen = SmallVec::<[((u64, u32), bool); 4]>::new();
    let mut excluded = Exclusions::new();
    for run in layout.lines().flat_map(|line| line.runs()) {
        let font = run.font();
        let face = (font.data.id(), font.index);
        if face == primary_face {
            continue;
        }
        let is_primary = if let Some((_, is_primary)) = seen.iter().find(|(key, _)| *key == face) {
            *is_primary
        } else {
            let is_primary = family.fonts().iter().any(|info| {
                info.index() == font.index
                    && info
                        .load(Some(sources))
                        .is_some_and(|blob| blob.id() == face.0)
            });
            seen.push((face, is_primary));
            is_primary
        };
        let range = run.text_range();
        if !is_primary && !range.is_empty() {
            excluded.push(range);
        }
    }
    excluded
}
