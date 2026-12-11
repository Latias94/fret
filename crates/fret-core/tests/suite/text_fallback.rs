use std::sync::Arc;

use font_test_data::AHEM;
use fret_core::layout::{Direction, LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{
    Blob, CjkLocale, GenericFamily, RichText, TextLayoutCache, TextSpan, TextStyle,
};
use fret_core::{NodeId, NodeKind, NodeStyle, TreeId, UiTree};
use fret_render::{DrawList, PositionedGlyph};

#[cfg(feature = "bundled-fonts")]
#[test]
fn bundled_cache_resolves_noto_sans_without_system_font_discovery() {
    let mut cache = TextLayoutCache::with_bundled_fonts();
    assert!(cache.has_fonts());
    let node = text_node();
    let style = TextStyle::default();
    let font = cache.shape_glyph_runs(
        node,
        "Aa",
        style.resolve(Direction::Ltr, None, 16.0),
        None,
        1.0,
    )[0]
    .key
    .font_id;
    assert_eq!(
        cache.font(font).unwrap().face.data.data(),
        ttf_noto_sans::REGULAR
    );
    assert_eq!(cache.fallback_families(CjkLocale::Ja).len(), 0);
}
use parley::fontique::{FamilyId, FontInfoOverride, UnicodeRangeSet};

const CJK: &[u8] = include_bytes!("../../../fret-wgpu/tests/fixtures/atlas_cjk.otf");

fn register(cache: &mut TextLayoutCache, name: &str, bytes: &'static [u8]) -> (FamilyId, u64) {
    register_blob(cache, name, Blob::new(Arc::new(bytes)))
}

fn register_blob(cache: &mut TextLayoutCache, name: &str, blob: Blob<u8>) -> (FamilyId, u64) {
    // Distinct blobs let us observe the chosen face even when the glyph outlines are identical.
    let id = blob.id();
    let families = cache.font_collection_mut().register_fonts(
        blob,
        Some(FontInfoOverride {
            family_name: Some(name),
            ..Default::default()
        }),
    );
    assert_eq!(families.len(), 1);
    (families[0].0, id)
}

fn rich_glyphs(
    cache: &mut TextLayoutCache,
    rich: RichText,
    locale: Option<&str>,
) -> Vec<PositionedGlyph> {
    rich_glyphs_with_family(cache, rich, locale, None)
}

fn rich_glyphs_with_family(
    cache: &mut TextLayoutCache,
    rich: RichText,
    locale: Option<&str>,
    family: Option<&str>,
) -> Vec<PositionedGlyph> {
    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Ltr, locale.map(Into::into));
    let root = tree.spawn(NodeKind::RichText(Arc::new(rich)), NodeStyle::default());
    if let Some(family) = family {
        tree.node_mut(root)
            .unwrap()
            .set_text_style(Some(TextStyle::default().with(|style| {
                style.font_family = family.into();
            })))
            .unwrap();
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 80.0])).with_text(cache, 1.0));
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, cache, &mut PaintCache::new(), 1.0, &mut list);
    list.glyphs().to_vec()
}

#[test]
fn explicit_emoji_family_precedes_the_generic_color_families() {
    let mut cache = TextLayoutCache::new();
    let (generic, generic_face) = register(&mut cache, "Generic Color", font_test_data::CBDT);
    let (explicit, explicit_face) = register(&mut cache, "Explicit Color", font_test_data::CBDT);
    cache
        .font_collection_mut()
        .set_generic_families(GenericFamily::Emoji, [generic, explicit].into_iter());
    let shape = |cache: &mut TextLayoutCache, span_family: Option<&str>| {
        let glyphs = rich_glyphs(
            cache,
            RichText {
                text: "😀".into(),
                spans: vec![TextSpan {
                    range: 0..4,
                    font_family: span_family.map(Into::into),
                    ..Default::default()
                }],
                ..Default::default()
            },
            None,
        );
        assert_eq!(glyphs.len(), 1);
        assert_ne!(glyphs[0].key.glyph_id, 0);
        cache.font(glyphs[0].key.font_id).unwrap().face.data.id()
    };
    assert_eq!(shape(&mut cache, None), generic_face);
    assert_eq!(shape(&mut cache, Some("Explicit Color")), explicit_face);
}

#[test]
fn japanese_span_uses_regional_fallback_before_the_paragraphs_authored_han_face() {
    let mut cache = TextLayoutCache::new();
    let (_, latin) = register(&mut cache, "Latin", AHEM);
    let (_, paragraph) = register(&mut cache, "Paragraph Han", CJK);
    let (_, japanese) = register(&mut cache, "Japanese Han", CJK);
    cache.set_fallback_families(CjkLocale::Ja, &["Japanese Han"]);
    let glyphs = rich_glyphs_with_family(
        &mut cache,
        RichText {
            text: "丁 A丁".into(),
            spans: vec![TextSpan {
                range: 4..8,
                font_family: Some("Latin".into()),
                ..Default::default()
            }],
            ..Default::default()
        },
        Some("ja-JP"),
        Some("Paragraph Han, Latin"),
    );
    let glyphs: Vec<_> = glyphs
        .iter()
        .filter(|glyph| glyph.key.glyph_id != 0)
        .collect();
    assert_eq!(glyphs.len(), 4);
    for (i, expected) in [(0, paragraph), (2, latin), (3, japanese)] {
        assert_eq!(
            cache.font(glyphs[i].key.font_id).unwrap().face.data.id(),
            expected
        );
    }
}

#[test]
fn family_local_features_apply_to_span_subsets_that_exclude_space() {
    for tag in [*b"cv01", *b"ss01"] {
        let mut cache = TextLayoutCache::new();
        let mut data = font_test_data::NOTOSERIF_AUTOHINT_SHAPING.to_vec();
        let liga = data.windows(4).position(|bytes| bytes == b"liga").unwrap();
        data[liga..liga + 4].copy_from_slice(&tag);
        let subset = Blob::new(Arc::new(data));
        let face = subset.id();
        let letters = UnicodeRangeSet::new(std::iter::once(u32::from('a')..=u32::from('z')));
        let families = cache.font_collection_mut().register_fonts(
            subset,
            Some(FontInfoOverride {
                family_name: Some("Letters Only"),
                unicode_range: Some(&letters),
                ..Default::default()
            }),
        );
        assert_eq!(families.len(), 1);
        let shape = |cache: &mut TextLayoutCache, value| {
            rich_glyphs(
                cache,
                RichText {
                    text: "ffi".into(),
                    spans: vec![TextSpan {
                        range: 0..3,
                        font_family: Some("Letters Only".into()),
                        font_features: Some([(tag, value)].into_iter().collect()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                None,
            )
        };
        assert_eq!(shape(&mut cache, 0).len(), 3);
        let ligature = shape(&mut cache, 1);
        assert_eq!(ligature.len(), 1);
        assert_ne!(ligature[0].key.glyph_id, 0);
        assert_eq!(
            cache.font(ligature[0].key.font_id).unwrap().face.data.id(),
            face
        );
    }
}

#[test]
fn mono_span_preserves_the_regional_cjk_and_general_fallbacks() {
    let mut cache = TextLayoutCache::new();
    let (_, mono) = register(&mut cache, "mono", AHEM);
    let (_, regional) = register(&mut cache, "Han", CJK);
    let (_, general) = register(&mut cache, "General", ttf_noto_sans::REGULAR);
    cache.set_fallback_families(CjkLocale::Ja, &["Han"]);
    cache.set_default_fallback_families(&["General"]);
    let text = "A丁Ж";
    let glyphs = rich_glyphs(
        &mut cache,
        RichText {
            text: text.into(),
            spans: vec![TextSpan {
                range: 0..text.len(),
                font_family: Some("mono".into()),
                ..Default::default()
            }],
            ..Default::default()
        },
        Some("ja-JP"),
    );
    assert_eq!(glyphs.len(), 3);
    for (glyph, face) in glyphs.iter().zip([mono, regional, general]) {
        assert_ne!(glyph.key.glyph_id, 0);
        assert_eq!(cache.font(glyph.key.font_id).unwrap().face.data.id(), face);
    }
}

#[test]
fn span_character_variants_and_stylistic_sets_apply_only_to_the_primary_family() {
    for tag in [*b"cv01", *b"ss01"] {
        let mut cache = TextLayoutCache::new();
        let mut font = font_test_data::NOTOSERIF_AUTOHINT_SHAPING.to_vec();
        let liga = font.windows(4).position(|bytes| bytes == b"liga").unwrap();
        font[liga..liga + 4].copy_from_slice(&tag);
        let (_, serif) = register_blob(&mut cache, "Feature Serif", Blob::new(Arc::new(font)));
        let (_, primary) = register(&mut cache, "Primary Han", CJK);
        cache.set_default_fallback_families(&["Feature Serif"]);
        let shape = |cache: &mut TextLayoutCache, value| {
            rich_glyphs(
                cache,
                RichText {
                    text: "ffi 丁ffi".into(),
                    spans: vec![
                        TextSpan {
                            range: 0..3,
                            font_family: Some("Feature Serif".into()),
                            font_features: Some([(tag, value)].into_iter().collect()),
                            ..Default::default()
                        },
                        TextSpan {
                            range: 4..10,
                            font_family: Some("Primary Han".into()),
                            font_features: Some([(tag, value)].into_iter().collect()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                None,
            )
        };
        let disabled = shape(&mut cache, 0);
        let enabled = shape(&mut cache, 1);
        assert_eq!(disabled.len(), 8);
        assert_eq!(enabled.len(), 6);
        assert_ne!(enabled[0].key.glyph_id, disabled[0].key.glyph_id);
        assert_eq!(
            cache.font(enabled[0].key.font_id).unwrap().face.data.id(),
            serif
        );
        assert_eq!(
            cache.font(enabled[2].key.font_id).unwrap().face.data.id(),
            primary
        );
        assert_eq!(
            enabled[3..]
                .iter()
                .map(|glyph| glyph.key)
                .collect::<Vec<_>>(),
            disabled[5..]
                .iter()
                .map(|glyph| glyph.key)
                .collect::<Vec<_>>()
        );
        assert!(enabled[3..].iter().all(|glyph| glyph.key.glyph_id != 0
            && cache.font(glyph.key.font_id).unwrap().face.data.id() == serif));
    }
}

#[test]
fn emoji_presentation_prefers_registered_color_while_vs15_preserves_the_primary() {
    let mut cache = TextLayoutCache::new();
    let node = text_node();
    let (_, mono) = register(&mut cache, "Mono", font_test_data::LAST_RESORT_HE);
    let color = Blob::new(Arc::new(font_test_data::CBDT));
    let emoji = color.id();
    assert_eq!(cache.register_font_blob(color), 1);
    for (text, expected) in [("😀", emoji), ("😀\u{fe0f}", emoji), ("😀\u{fe0e}", mono)] {
        let selected = faces(&mut cache, node, text, "Mono", None);
        assert_eq!(selected.first(), Some(&expected), "{text:?}");
        assert!(selected.iter().all(|face| *face == expected), "{text:?}");
    }
}

#[test]
fn text_and_text_input_render_the_same_fallback_color_emoji_and_advance() {
    use fret_core::{
        FocusMode, UiValue, Utf16Range,
        layout::{LayoutPass, Length, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextVerticalAlign,
    };
    use fret_render::{
        Affine2d, DrawCmd, DrawList, FontResolver, GlyphRunSource, UiSurface,
        raster::{GlyphRaster, GlyphRasterizer, MAX_MASK_EXTENT, RasterContent, RasterImage},
    };

    let mut cache = TextLayoutCache::new();
    let (_, latin) = register(&mut cache, "Primary", ttf_noto_sans::REGULAR);
    let (emoji_family, emoji) = register(&mut cache, "Color Emoji", font_test_data::CBDT);
    cache
        .font_collection_mut()
        .set_generic_families(GenericFamily::Emoji, [emoji_family].into_iter());

    let mut rasterizer = GlyphRasterizer::default();
    for scale in [1.0, 1.5, 2.0] {
        let mut snapshot = |editing| {
            let mut tree = UiTree::new();
            let node = tree.spawn(
                NodeKind::Text("A😀B".into()),
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(160.0);
                    style.height = Length::Px(64.0);
                    style.focus_mode = FocusMode::All;
                }),
            );
            if editing {
                tree.set_text_input(node, Some(Default::default()));
            }
            let mut style = tree.node_mut(node).unwrap();
            assert!(style.apply_property("font-family", &UiValue::Str("Primary".into())));
            assert!(style.apply_property("font-size", &UiValue::I64(32)));
            assert!(style.apply_property("text-box-trim", &UiValue::Str("none".into())));
            assert!(tree.set_text_vertical_align(node, Some(TextVerticalAlign::Top)));
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([160.0, 64.0]))
                    .with_text(&mut cache, scale)
                    .for_surface(UiSurface::ScreenOverlay {
                        width: 160.0,
                        height: 64.0,
                        scale_factor: scale,
                    }),
            );
            if editing {
                assert!(tree.set_focus_in(node, node));
            }

            let mut draws = DrawList::new();
            extract_draw_list(
                &tree,
                node,
                &mut cache,
                &mut PaintCache::new(),
                scale,
                &mut draws,
            );
            let [a, smile, b] = draws.glyphs() else {
                panic!("expected one glyph for each grapheme");
            };
            for (glyph, face) in [(a, latin), (smile, emoji), (b, latin)] {
                assert_ne!(glyph.key.glyph_id, 0);
                assert_eq!(cache.font(glyph.key.font_id).unwrap().face.data.id(), face);
            }
            assert!(draws.commands().iter().any(|command| matches!(
                command,
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Text { start, count },
                    tint_color_glyphs: false,
                    ..
                } if *start <= 1 && 1 < start + count
            )));
            let placement = GlyphRaster::screen(scale, Affine2d::IDENTITY)
                .unwrap()
                .placement(*smile, 0.0)
                .unwrap();
            let mut image = RasterImage::new();
            let bitmap = rasterizer
                .scale(
                    cache.font_scope(),
                    cache.resolve_font(smile.key.font_id).unwrap(),
                    placement.variant,
                    MAX_MASK_EXTENT,
                )
                .unwrap()
                .render_into(&mut image)
                .unwrap();
            assert_eq!(image.content, RasterContent::Color);
            assert!(
                image
                    .data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|rgba| rgba[3] > 0 && rgba[0] != rgba[2])
            );

            let advance = if editing {
                let mut caret = |unit| {
                    tree.bounds_for_range_utf16(node, Utf16Range::new(unit, unit), &mut cache)
                        .unwrap()
                        .x
                };
                caret(3) - caret(1)
            } else {
                b.x - smile.x
            };
            assert!(advance > 0.0);
            (smile.key, smile.x - a.x, advance, bitmap.bounds, image.data)
        };
        let label = snapshot(false);
        let field = snapshot(true);
        assert_eq!(
            (label.0, label.1, label.3, label.4),
            (field.0, field.1, field.3, field.4)
        );
        assert!((label.2 - field.2).abs() < 1.0 / scale);
    }
}

fn text_node() -> (TreeId, NodeId) {
    let mut tree = UiTree::new();
    (
        tree.id(),
        tree.spawn(NodeKind::Text("".into()), NodeStyle::default()),
    )
}

fn faces(
    cache: &mut TextLayoutCache,
    node: (TreeId, NodeId),
    text: &str,
    family: &str,
    locale: Option<&str>,
) -> Vec<u64> {
    let style = TextStyle::default().with(|s| s.font_family = family.into());
    let locale = locale.map(Into::into);
    let glyphs = cache.shape_glyph_runs(
        node,
        text,
        style.resolve(Direction::Ltr, locale.as_ref(), 16.0),
        None,
        1.0,
    );
    let ids: Vec<_> = glyphs
        .iter()
        .map(|glyph| {
            assert_ne!(glyph.key.glyph_id, 0, "missing glyph in {text:?}");
            glyph.key.font_id
        })
        .collect();
    ids.into_iter()
        .map(|id| cache.font(id).unwrap().face.data.id())
        .collect()
}

#[test]
fn unified_han_uses_the_paragraph_locale_even_when_another_variant_leads_sans_serif() {
    let mut cache = TextLayoutCache::new();
    let node = text_node();
    let (jp_id, ja) = register(&mut cache, "Hiragino Sans", CJK);
    let (latin_id, latin) = register(&mut cache, "UI Latin", AHEM);
    let (sc_id, hans) = register(&mut cache, "Microsoft YaHei", CJK);
    let (tc_id, hant) = register(&mut cache, "PingFang TC", CJK);
    let (kr_id, ko) = register(&mut cache, "Malgun Gothic", CJK);
    cache.font_collection_mut().set_generic_families(
        GenericFamily::SansSerif,
        [jp_id, latin_id, sc_id, tc_id, kr_id].into_iter(),
    );

    for (tag, han) in [
        ("zh-Hans", hans),
        ("zh-Hant", hant),
        ("ja-JP", ja),
        ("ko-KR", ko),
        ("zh", hans),
        ("zh-SG", hans),
        ("zh-tw", hant),
        ("zh-HK", hant),
        ("zh-MO", hant),
        ("zh-Hant-CN", hant),
        ("zh-Hans-TW", hans),
    ] {
        assert_eq!(
            faces(&mut cache, node, "A一é", "sans-serif", Some(tag)),
            [latin, han, latin],
            "{tag}"
        );
    }
    for tag in [None, Some("en-US"), Some("zh-Latn"), Some("?")] {
        assert_eq!(
            faces(&mut cache, node, "A一", "sans-serif", tag),
            [latin, ja],
            "{tag:?}"
        );
    }
}

#[test]
fn custom_order_respects_authored_families_latin_and_actual_glyph_coverage() {
    let mut cache = TextLayoutCache::new();
    let node = text_node();
    let (base_id, base) = register(&mut cache, "UI Sans", AHEM);
    cache
        .font_collection_mut()
        .set_generic_families(GenericFamily::SansSerif, [base_id].into_iter());
    let (_, builtin) = register(&mut cache, "Noto Sans CJK JP", CJK);
    let (_, first) = register(&mut cache, "Studio Roman", AHEM);
    let (_, second) = register(&mut cache, "Studio, Han", CJK);
    let (_, explicit) = register(&mut cache, "Brand, Text", AHEM);
    let ja = Some("ja");

    assert_eq!(
        faces(&mut cache, node, "A一", "sans-serif", ja),
        [base, builtin]
    );
    let before = cache.font_scope();
    let preferences = ["Unavailable", "Studio Roman", "Studio, Han", "STUDIO ROMAN"];
    cache.set_fallback_families(CjkLocale::Ja, &preferences);
    assert_ne!(cache.font_scope(), before);
    let configured = cache.font_scope();
    assert!(cache.fallback_families(CjkLocale::Ja).eq([
        "Studio Roman",
        "Studio, Han",
        "Noto Sans CJK JP"
    ]));
    cache.set_fallback_families(CjkLocale::Ja, &preferences);
    assert_eq!(cache.font_scope(), configured);

    // Ahem covers Latin and U+4E00 but lacks U+4E01. The atlas subset covers both ideographs.
    assert_eq!(
        faces(&mut cache, node, "A一丁é", "sans-serif", ja),
        [base, first, second, base]
    );
    for family in ["'Brand, Text', sans-serif", "'Brand, Text'"] {
        assert_eq!(
            faces(&mut cache, node, "A一丁é", family, ja),
            [explicit, explicit, second, explicit]
        );
    }
    cache.set_fallback_families(CjkLocale::Ja, &["Studio, Han", "Studio Roman"]);
    assert_eq!(
        faces(&mut cache, node, "A一土", "sans-serif", ja),
        [base, second, first]
    );
    cache.set_fallback_families(CjkLocale::Ja, &[]);
    assert_eq!(
        faces(&mut cache, node, "A一土", "sans-serif", ja),
        [base, builtin, base]
    );
}

#[test]
fn regional_cjk_precedes_automatic_monospace_fallback_without_reordering_latin() {
    let mut cache = TextLayoutCache::new();
    let node = text_node();
    let generic = Blob::new(Arc::new(AHEM));
    let latin = generic.id();
    assert_eq!(cache.register_font_blob(generic), 1);
    let (_, regional) = register(&mut cache, "Studio Han", CJK);
    let (_, brand) = register(&mut cache, "Brand", AHEM);
    let (_, general) = register(&mut cache, "General", AHEM);
    cache.set_fallback_families(CjkLocale::Ja, &["Studio Han"]);
    cache.set_default_fallback_families(&["General"]);

    for stack in ["ui-monospace", "monospace", "ui-monospace, sans-serif"] {
        assert_eq!(
            faces(&mut cache, node, "A一é", stack, Some("ja-JP")),
            [latin, regional, latin],
            "{stack}"
        );
        assert_eq!(
            faces(&mut cache, node, "A一é", stack, None),
            [latin; 3],
            "{stack}"
        );
        assert_eq!(
            faces(
                &mut cache,
                node,
                "A一丁é",
                &format!("Brand, {stack}"),
                Some("ja-JP")
            ),
            [brand, brand, regional, brand],
            "{stack}"
        );
    }
    assert_eq!(
        faces(&mut cache, node, "A一é", "sans-serif", Some("ja-JP")),
        [general, regional, general]
    );
}

#[test]
fn names_follow_font_registration_collection_clear_and_reregistration() {
    let mut cache = TextLayoutCache::new();
    let node = text_node();
    cache.set_fallback_families(CjkLocale::Ko, &["Fret Atlas CJK"]);
    assert_eq!(cache.fallback_families(CjkLocale::Ko).len(), 0);
    assert!(!cache.has_fonts());
    assert_eq!(cache.register_font_bytes(AHEM), 1);
    let original = faces(&mut cache, node, "一", "sans-serif", Some("ko"));

    assert_eq!(cache.register_font_bytes(CJK), 1);
    assert!(
        cache
            .fallback_families(CjkLocale::Ko)
            .eq(["Fret Atlas CJK"])
    );
    let atlas = faces(&mut cache, node, "一", "'Fret Atlas CJK'", None);
    assert_ne!(original, atlas);
    assert_eq!(
        faces(&mut cache, node, "一", "sans-serif", Some("ko")),
        atlas
    );

    cache.font_collection_mut().clear();
    assert_eq!(cache.fallback_families(CjkLocale::Ko).len(), 0);
    let (family, replacement) = register(&mut cache, "Fret Atlas CJK", CJK);
    assert_ne!(atlas, [replacement]);
    assert_eq!(
        faces(&mut cache, node, "一", "sans-serif", Some("ko")),
        [replacement]
    );

    let fonts = cache.font_collection_mut();
    let info = fonts.family(family).unwrap();
    let face = info.default_font().unwrap();
    assert!(fonts.unregister_font(family, face.width(), face.style(), face.weight()));
    // Fontique retains this family name after its final face is unregistered.
    assert_eq!(fonts.family_id("Fret Atlas CJK"), Some(family));
    assert_eq!(cache.fallback_families(CjkLocale::Ko).len(), 0);
}

#[test]
fn regional_font_run_includes_cjk_and_fullwidth_punctuation() {
    use fret_core::{
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::RichText,
    };
    use fret_render::{DrawCmd, DrawList};

    let phrase = "错误：无法保存，请重试！。︱";
    let mut cache = TextLayoutCache::new();
    // Use two distinguishable faces with deterministic coverage in all three punctuation blocks.
    let (generic_id, _) = register(&mut cache, "Generic CJK", font_test_data::LAST_RESORT_HE);
    let (_, regional) = register(&mut cache, "Regional CJK", font_test_data::LAST_RESORT_HE);
    cache.set_fallback_families(CjkLocale::ZhHans, &["Regional CJK"]);

    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Ltr, Some("zh-Hans".into()));
    let root = tree.spawn(
        NodeKind::RichText(Arc::new(RichText {
            text: phrase.into(),
            ..Default::default()
        })),
        NodeStyle::default(),
    );
    let mut list = DrawList::new();
    let mut paint = PaintCache::new();
    for (generic, name) in [
        (GenericFamily::SansSerif, "sans-serif"),
        (GenericFamily::SystemUi, "system-ui"),
        (GenericFamily::UiSansSerif, "ui-sans-serif"),
    ] {
        cache
            .font_collection_mut()
            .set_generic_families(generic, [generic_id].into_iter());
        tree.node_mut(root)
            .unwrap()
            .set_text_style(Some(
                TextStyle::default().with(|style| style.font_family = name.into()),
            ))
            .unwrap();
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([1_000.0, 80.0])).with_text(&mut cache, 1.0),
        );
        extract_draw_list(&tree, root, &mut cache, &mut paint, 1.0, &mut list);
        assert_eq!(
            list.commands()
                .iter()
                .filter(|cmd| matches!(cmd, DrawCmd::GlyphRun { .. }))
                .count(),
            1,
            "{name}"
        );
        assert_eq!(list.glyphs().len(), phrase.chars().count());
        assert!(list.glyphs().iter().all(|glyph| glyph.key.glyph_id != 0
            && cache.font(glyph.key.font_id).unwrap().face.data.id() == regional));
    }
}

#[test]
fn general_fallback_order_respects_authored_faces_and_the_cjk_region() {
    let mut cache = TextLayoutCache::new();
    let node = text_node();
    cache.set_default_fallback_families(&["Preferred", "Alternate"]);
    assert_eq!(cache.default_fallback_families().len(), 0);
    let (base, _) = register(&mut cache, "Base", AHEM);
    let (_, alternate) = register(&mut cache, "Alternate", AHEM);
    let (_, preferred) = register(&mut cache, "Preferred", AHEM);
    let (_, brand) = register(&mut cache, "Brand", AHEM);
    let (_, regional) = register(&mut cache, "Noto Sans CJK JP", CJK);
    cache
        .font_collection_mut()
        .set_generic_families(GenericFamily::SystemUi, [base].into_iter());

    assert!(
        cache
            .default_fallback_families()
            .eq(["Preferred", "Alternate"])
    );
    assert_eq!(faces(&mut cache, node, "A", "system-ui", None), [preferred]);
    assert_eq!(
        faces(&mut cache, node, "A", "Brand, system-ui", None),
        [brand]
    );
    assert_eq!(
        faces(&mut cache, node, "A一", "system-ui", Some("ja")),
        [preferred, regional]
    );

    cache.set_default_fallback_families(&["Alternate", "Preferred"]);
    assert_eq!(faces(&mut cache, node, "A", "system-ui", None), [alternate]);
    cache.set_default_fallback_families(&[]);
    assert_eq!(cache.default_fallback_families().len(), 0);
}

#[test]
fn single_line_editor_keeps_exact_vertical_geometry_across_font_fallback() {
    use fret_core::{
        ChangeSource, FocusMode, InputEvent, UiValue, Utf16Range,
        layout::{LayoutPass, Length, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextVerticalAlign,
    };
    use fret_render::{DrawList, UiSurface};

    let mut cache = TextLayoutCache::new();
    let (_, latin) = register(&mut cache, "Primary", ttf_noto_sans::REGULAR);
    let (_, han) = register(&mut cache, "Regional", CJK);
    let (emoji_family, emoji) = register(&mut cache, "Color Emoji", font_test_data::CBDT);
    cache
        .font_collection_mut()
        .set_generic_families(GenericFamily::Emoji, [emoji_family].into_iter());
    cache.set_fallback_families(CjkLocale::Ja, &["Regional"]);

    for scale in [1.0, 1.5, 2.0] {
        for (trim, align, line_height, fixed_height) in [
            ("auto", TextVerticalAlign::Center, None, None),
            ("none", TextVerticalAlign::Top, Some(36.5), None),
            ("cap-baseline", TextVerticalAlign::Bottom, None, Some(48.0)),
        ] {
            let mut tree = UiTree::new();
            tree.set_root_language(Direction::Ltr, Some("ja-JP".into()));
            let field = tree.spawn(
                NodeKind::Text("A".into()),
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(160.0);
                    if let Some(height) = fixed_height {
                        style.height = Length::Px(height);
                    }
                    style.focus_mode = FocusMode::All;
                }),
            );
            tree.set_text_input(field, Some(Default::default()));
            let mut node = tree.node_mut(field).unwrap();
            assert!(node.apply_property("font-family", &UiValue::Str("Primary".into())));
            assert!(node.apply_property("font-size", &UiValue::I64(20)));
            if trim != "auto" {
                assert!(node.apply_property("text-box-trim", &UiValue::Str(trim.into())));
            }
            if let Some(line_height) = line_height {
                assert!(node.apply_property("line-height", &UiValue::F64(line_height)));
            }
            assert!(node.apply_property("placeholder", &UiValue::Str("A一😀".into())));
            assert!(tree.set_text_vertical_align(field, Some(align)));
            assert!(tree.set_focus_in(field, field));

            let mut list = DrawList::new();
            let mut paint = PaintCache::new();
            let mut snapshot = |tree: &mut UiTree, cache: &mut TextLayoutCache, ids: &[u64]| {
                tree.layout(
                    LayoutPass::new(ViewportMetrics::new([200.0, 100.0]))
                        .with_text(cache, scale)
                        .for_surface(UiSurface::ScreenOverlay {
                            width: 200.0,
                            height: 100.0,
                            scale_factor: scale,
                        }),
                );
                assert!(tree.set_text_selection_utf16(field, [0, 0]));
                extract_draw_list(tree, field, cache, &mut paint, scale, &mut list);
                let glyphs = list.glyphs();
                let draft = tree.text_edit(field).unwrap().draft();
                assert_eq!(
                    glyphs
                        .iter()
                        .map(|glyph| {
                            assert_ne!(glyph.key.glyph_id, 0);
                            cache.font(glyph.key.font_id).unwrap().face.data.id()
                        })
                        .collect::<Vec<_>>(),
                    ids,
                    "incorrect fallback faces for {draft:?}"
                );
                let baseline = glyphs[0].y;
                assert!(glyphs.iter().all(|glyph| glyph.y == baseline));
                let caret = tree
                    .bounds_for_range_utf16(field, Utf16Range::new(0, 0), cache)
                    .unwrap();
                let (_, line) = cache.semantic_lines(tree, field).next().unwrap();
                let runs = cache.semantic_runs(tree, field).unwrap();
                let content = runs[0].bounds;
                assert!(runs.iter().all(|run| {
                    [run.bounds.y, run.bounds.height] == [content.y, content.height]
                }));
                if !draft.is_empty() {
                    let end = draft.chars().next().unwrap().len_utf16();
                    let range = tree
                        .bounds_for_range_utf16(field, Utf16Range::new(0, end), cache)
                        .unwrap();
                    assert_eq!([range.y, range.height], [caret.y, caret.height]);
                    assert!(range.width > 0.0);
                    let point = |fraction| [range.x + range.width * fraction, baseline - 1.0];
                    assert_eq!(
                        tree.char_index_for_point_utf16(field, point(0.25), cache),
                        Some(0)
                    );
                    assert_eq!(
                        tree.char_index_for_point_utf16(field, point(0.75), cache),
                        Some(end)
                    );
                }
                let ime = tree.ime_query(field, cache).unwrap();
                if ime.marked_range_utf16.is_some() {
                    assert!(ime.cursor_area.width > caret.width);
                }
                (
                    tree.bounds(field).unwrap().height,
                    baseline,
                    [caret.y, caret.height],
                    [line.y, line.height],
                    [content.y, content.height],
                    [ime.cursor_area.y, ime.cursor_area.height],
                )
            };

            let initial = snapshot(&mut tree, &mut cache, &[latin]);
            for (draft, faces) in [
                ("A一", &[latin, han][..]),
                ("A一😀", &[latin, han, emoji][..]),
                ("😀", &[emoji][..]),
                ("一", &[han][..]),
                ("", &[latin, han, emoji][..]),
                ("A", &[latin][..]),
            ] {
                let end = tree
                    .text_edit(field)
                    .unwrap()
                    .draft()
                    .encode_utf16()
                    .count();
                assert!(tree.replace_text_in_range_utf16(
                    field,
                    field,
                    Utf16Range::new(0, end),
                    draft,
                    ChangeSource::Keyboard,
                ));
                assert_eq!(
                    snapshot(&mut tree, &mut cache, faces),
                    initial,
                    "draft {draft:?}, scale {scale}, trim {trim}",
                );
            }

            assert!(tree.set_text_selection_utf16(field, [1, 1]));
            let _ = tree.dispatch(
                field,
                InputEvent::ImePreedit {
                    text: "一😀".into(),
                    selection_utf16: None,
                },
                Default::default(),
            );
            assert_eq!(tree.marked_range_utf16(field), Some(Utf16Range::new(1, 4)));
            assert_eq!(
                snapshot(&mut tree, &mut cache, &[latin, han, emoji]),
                initial
            );
        }
    }
}
