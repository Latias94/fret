use std::marker::PhantomData;

pub(crate) const EMBOLDEN_STRENGTH_EM: f32 = 1.0 / 32.0;
pub(crate) const EMBOLDEN_MITER_LIMIT: f32 = 6.0;

/// Borrowed face and instance data used to rasterize a draw list's glyphs.
#[derive(Debug, Clone, Copy)]
pub struct FontSource<'a> {
    /// Bytes of the font file or font collection.
    pub data: &'a [u8],
    /// Zero-based face index within `data`.
    pub index: u32,
    /// Variation coordinates in font axis order, normalized as signed 2.14 fixed point.
    pub normalized_coords: &'a [i16],
    /// Whether to apply synthetic bold when rasterizing the face.
    pub embolden: bool,
    /// Optional synthetic skew angle in degrees.
    pub skew_degrees: Option<f32>,
}

impl FontSource<'_> {
    /// Maximum per-axis synthetic bold displacement in ems, before skew or hinting.
    pub fn embolden_outset_em(self) -> f32 {
        if self.embolden {
            (EMBOLDEN_MITER_LIMIT + 1.0) * EMBOLDEN_STRENGTH_EM
        } else {
            0.0
        }
    }
}

/// Resolves local font IDs from the same font database that produced the draw list.
pub trait FontResolver {
    /// Returns the face and instance for `id`, or `None` if the ID cannot be resolved.
    fn resolve_font(&self, id: u32) -> Option<FontSource<'_>>;
}

/// Creates a resolver for manually authored draw lists from a face lookup.
pub fn font_resolver<'a, F>(lookup: F) -> impl FontResolver
where
    F: Fn(u32) -> Option<FontSource<'a>>,
{
    struct Lookup<'a, F>(F, PhantomData<&'a [u8]>);

    impl<'a, F: Fn(u32) -> Option<FontSource<'a>>> FontResolver for Lookup<'a, F> {
        fn resolve_font(&self, id: u32) -> Option<FontSource<'_>> {
            (self.0)(id)
        }
    }

    Lookup(lookup, PhantomData)
}
