use fret_core::text::TextLayoutCache;

/// Selects the initial font supply for a native host.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FontPolicy {
    /// Prefer system faces when enabled, with bundled faces available as a fallback.
    #[default]
    SystemFallback,
    /// Skip system discovery and start with bundled faces when enabled.
    BundledOnly,
}

pub(crate) fn text_cache(policy: FontPolicy) -> TextLayoutCache {
    #[cfg(feature = "system-fonts")]
    if policy == FontPolicy::SystemFallback {
        return system::text_cache();
    }
    #[cfg(not(feature = "system-fonts"))]
    let _ = policy;

    #[cfg(feature = "bundled-fonts")]
    {
        TextLayoutCache::with_bundled_fonts()
    }
    #[cfg(not(feature = "bundled-fonts"))]
    {
        TextLayoutCache::new()
    }
}

#[cfg(feature = "system-fonts")]
mod system {
    use std::collections::HashMap;

    use fontique::{Collection, FamilyId, Script, SourceKind};
    use fonttide::{
        Catalog, ClusterQuery, ContentDigest, FontLimits, FontQuery, FontRegistry, NoopCheckpoint,
        PlatformCatalog, ResolvedFace,
    };
    use fret_core::text::{Blob, GenericFamily, TextLayoutCache};

    const HAN: Script = Script::from_bytes(*b"Hani");

    pub(super) fn text_cache() -> TextLayoutCache {
        // Preserve installed family names and the platform's broader script fallbacks.
        let mut text = TextLayoutCache::with_system_fonts();
        #[cfg(feature = "bundled-fonts")]
        text.register_font_blob(Blob::new(std::sync::Arc::new(ttf_noto_sans::REGULAR)));
        if let Ok(registry) = platform_registry() {
            install_platform_faces(text.font_collection_mut(), &registry);
        }
        text
    }

    fn platform_registry() -> Result<FontRegistry, fonttide::Error> {
        let platform = PlatformCatalog::open(&NoopCheckpoint)?;
        // Large installed collections can serve through Fontique's existing path-backed sources.
        let limits = FontLimits {
            max_bytes: 32 * 1024 * 1024,
            ..FontLimits::default()
        };
        let catalog = Catalog::builder()
            .with_limits(limits)
            .with_platform(platform)
            .build(&NoopCheckpoint)?;
        Ok(FontRegistry::new(catalog))
    }

    fn install_platform_faces(fonts: &mut Collection, registry: &FontRegistry) {
        use fonttide::GenericFamily as NativeGeneric;

        let primary = |generic| {
            registry
                .resolve(&FontQuery::new([generic]), &NoopCheckpoint)
                .ok()
                .flatten()
                .map(|matched| matched.face)
        };
        let ui = primary(NativeGeneric::SystemUi);
        let sans = primary(NativeGeneric::SansSerif);
        let mut sources = HashMap::new();
        for (face, generics) in [
            (
                ui.as_ref().or(sans.as_ref()),
                &[GenericFamily::SystemUi, GenericFamily::UiSansSerif][..],
            ),
            (
                sans.as_ref().or(ui.as_ref()),
                &[GenericFamily::SansSerif][..],
            ),
        ] {
            if let Some(id) = face.and_then(|face| family_for_face(fonts, &mut sources, face)) {
                for &generic in generics {
                    prefer_generic(fonts, generic, id);
                }
            }
        }

        let fallback = |sample| {
            let query = ClusterQuery {
                base: ui.as_ref().or(sans.as_ref()),
                ..ClusterQuery::new(sample)
            };
            registry
                .resolve_fallback(&query, &NoopCheckpoint)
                .ok()
                .flatten()
        };
        if let Some(id) =
            fallback("一").and_then(|matched| family_for_face(fonts, &mut sources, &matched.face))
            && !fonts.fallback_families(HAN).any(|family| family == id)
        {
            // The untagged Han key also serves default Chinese locales in Fontique.
            fonts.append_fallbacks(HAN, std::iter::once(id));
        }
        if let Some(id) = fallback("👩‍💻")
            .or_else(|| fallback("😀"))
            .and_then(|matched| family_for_face(fonts, &mut sources, &matched.face))
        {
            prefer_generic(fonts, GenericFamily::Emoji, id);
        }
    }

    fn prefer_generic(fonts: &mut Collection, generic: GenericFamily, id: FamilyId) {
        if fonts.generic_families(generic).next() != Some(id) {
            let previous: Vec<_> = fonts
                .generic_families(generic)
                .filter(|&family| family != id)
                .collect();
            fonts.set_generic_families(generic, std::iter::once(id).chain(previous));
        }
    }

    fn family_for_face(
        fonts: &mut Collection,
        sources: &mut HashMap<ContentDigest, Vec<(u32, FamilyId)>>,
        face: &ResolvedFace,
    ) -> Option<FamilyId> {
        if let Some(path) = face.provenance().path()
            && let Some(family) = face
                .metadata()
                .family()
                .and_then(|name| fonts.family_by_name(name))
            && family.fonts().iter().any(|font| {
                matches!(font.source().kind(), SourceKind::Path(source) if source.as_ref() == path)
                    && (!face.bytes().starts_with(b"ttcf") || font.index() == face.face_index())
            })
        {
            return Some(family.id());
        }

        sources
            .entry(face.content_digest())
            .or_insert_with(|| {
                fonts
                    .register_fonts(Blob::new(face.data().shared_bytes()), None)
                    .into_iter()
                    .flat_map(|(id, faces)| faces.into_iter().map(move |font| (font.index(), id)))
                    .collect()
            })
            .iter()
            .find_map(|&(index, id)| (index == face.face_index()).then_some(id))
    }

    #[cfg(test)]
    mod tests {
        use super::super::tests::shape_face;
        use super::*;

        #[test]
        fn admitted_faces_shape_primary_and_han_from_supplied_bytes() {
            let latin = ttf_noto_sans::REGULAR;
            let existing =
                include_bytes!("../../../../registries/fret-ui-app/fonts/InterVariable.ttf");
            let han = include_bytes!("../../../fret-wgpu/tests/fixtures/atlas_cjk.otf");
            let catalog = Catalog::builder()
                .with_source(latin.to_vec())
                .with_source(han.to_vec())
                .build(&NoopCheckpoint)
                .unwrap();
            let mut cache = TextLayoutCache::new();
            cache.register_font_bytes(existing);
            install_platform_faces(cache.font_collection_mut(), &FontRegistry::new(catalog));

            assert!(
                shape_face(&mut cache, "A", "system-ui")
                    .unwrap()
                    .data
                    .data()
                    == latin
            );
            assert!(
                shape_face(&mut cache, "一", "sans-serif")
                    .unwrap()
                    .data
                    .data()
                    == han
            );
        }

        #[test]
        fn system_policy_shapes_available_native_fonts() {
            use super::super::{FontPolicy, text_cache};

            let Ok(registry) = platform_registry() else {
                return;
            };
            let primary = FontQuery::new([fonttide::GenericFamily::SystemUi]);
            let has_native_primary = registry
                .resolve(&primary, &NoopCheckpoint)
                .is_ok_and(|matched| matched.is_some());
            let mut baseline = TextLayoutCache::with_system_fonts();
            let mut cache = text_cache(FontPolicy::default());

            for (sample, family, platform_available) in [
                ("A", "system-ui", has_native_primary),
                ("一", "sans-serif", has_native_cluster(&registry, "一")),
                ("😀", "sans-serif", has_native_cluster(&registry, "😀")),
            ] {
                let previous = shape_face(&mut baseline, sample, family);
                if platform_available || previous.is_some() {
                    let face = shape_face(&mut cache, sample, family)
                        .unwrap_or_else(|| panic!("missing native glyph for {sample:?}"));
                    assert!(
                        face.data.data() != ttf_noto_sans::REGULAR
                            || previous
                                .is_some_and(|face| face.data.data() == ttf_noto_sans::REGULAR),
                        "bundled fallback used for {sample:?}"
                    );
                }
            }
        }

        fn has_native_cluster(registry: &FontRegistry, sample: &str) -> bool {
            registry
                .resolve_fallback(&ClusterQuery::new(sample), &NoopCheckpoint)
                .is_ok_and(|matched| matched.is_some())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_only_has_exactly_the_configured_bundled_families() {
        let mut cache = text_cache(FontPolicy::BundledOnly);
        #[cfg(feature = "bundled-fonts")]
        {
            assert!(cache.font_collection_mut().family_names().eq(["Noto Sans"]));
            let face = shape_face(&mut cache, "A", "sans-serif").unwrap();
            assert!(face.data.data() == ttf_noto_sans::REGULAR);
        }
        #[cfg(not(feature = "bundled-fonts"))]
        assert!(!cache.has_fonts());
    }

    #[cfg(not(feature = "system-fonts"))]
    #[test]
    fn default_policy_uses_only_compiled_font_sources() {
        assert_eq!(FontPolicy::default(), FontPolicy::SystemFallback);
        assert_eq!(
            text_cache(FontPolicy::default()).has_fonts(),
            cfg!(feature = "bundled-fonts")
        );
    }

    #[cfg(any(feature = "system-fonts", feature = "bundled-fonts"))]
    pub(super) fn shape_face<'a>(
        cache: &'a mut TextLayoutCache,
        sample: &str,
        family: &str,
    ) -> Option<&'a fret_core::text::FontData> {
        use fret_core::{NodeKind, NodeStyle, UiTree, layout::Direction, text::TextStyle};

        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Text(sample.into()), NodeStyle::default());
        let style = TextStyle::default().with(|style| style.font_family = family.into());
        let glyph = cache
            .shape_glyph_runs(
                (tree.id(), node),
                sample,
                style.resolve(Direction::Ltr, None, 16.0),
                None,
                1.0,
            )
            .first()?
            .key;
        if glyph.glyph_id == 0 {
            return None;
        }
        cache.font(glyph.font_id).map(|font| &font.face)
    }
}
