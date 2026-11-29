use std::marker::PhantomData;

/// Borrowed face and instance data used to rasterize a draw list's glyphs.
#[derive(Debug, Clone, Copy)]
pub struct FontSource<'a> {
    pub data: &'a [u8],
    pub index: u32,
    pub normalized_coords: &'a [i16],
    pub embolden: bool,
    pub skew_degrees: Option<f32>,
}

/// Resolves local font IDs from the same font database that produced the draw list.
pub trait FontResolver {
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
