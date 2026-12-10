use fret_core::text::TextLayoutCache;

pub(super) fn test_text() -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    text
}
