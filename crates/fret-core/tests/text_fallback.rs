use std::sync::Arc;

use font_test_data::AHEM;
use fret_core::layout::Direction;
use fret_core::text::{Blob, CjkLocale, GenericFamily, TextLayoutCache, TextStyle};
use fret_core::{NodeId, NodeKind, NodeStyle, TreeId, UiTree};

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
use parley::fontique::{FamilyId, FontInfoOverride};

const CJK: &[u8] = include_bytes!("../../fret-wgpu/tests/fixtures/atlas_cjk.otf");

fn register(cache: &mut TextLayoutCache, name: &str, bytes: &'static [u8]) -> (FamilyId, u64) {
    // Distinct blobs let us observe the chosen face even when the glyph outlines are identical.
    let blob = Blob::new(Arc::new(bytes));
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
