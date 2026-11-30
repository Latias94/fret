//! Shared, immutable SVG path data for monochrome icons.

use std::{
    borrow::Cow,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, atomic::AtomicU64},
};

use crate::draw_list::next_id;

static NEXT_ICON: AtomicU64 = AtomicU64::new(0);

/// Process-unique identity of an immutable icon. Clones share an identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IconId(u64);

/// How to paint one path in the icon's view box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IconStyle {
    /// Fill using the nonzero winding rule.
    Fill,
    /// Fill using the even-odd rule.
    EvenOddFill,
    /// Stroke with round caps and joins. Width uses the 24×24 view box units.
    Stroke { width: f32 },
}

/// SVG `d` data and its paint style. Each path contributes to the same tinted mask.
#[derive(Debug, Clone, PartialEq)]
pub struct IconPath {
    pub data: Cow<'static, str>,
    pub style: IconStyle,
}

impl IconPath {
    pub fn new(data: impl Into<Cow<'static, str>>, style: IconStyle) -> Self {
        Self {
            data: data.into(),
            style,
        }
    }
}

#[derive(Debug)]
struct IconData {
    id: IconId,
    paths: Box<[IconPath]>,
    fingerprint: u64,
}

/// A reusable monochrome icon in SVG view box `0 0 24 24` coordinates.
///
/// Supply the `d` data for each path in paint order and select its fill or stroke.
/// Clone the icon to share its geometry and cached atlas mask across nodes and surfaces.
/// The caller supplies the tint when painting the icon.
#[derive(Debug, Clone)]
pub struct Icon(Arc<IconData>);

impl Icon {
    pub const VIEW_BOX_SIZE: f32 = 24.0;

    pub fn new(paths: impl Into<Box<[IconPath]>>) -> Self {
        let paths = paths.into();
        let mut hash = DefaultHasher::new();
        paths.len().hash(&mut hash);
        for path in &paths {
            path.data.hash(&mut hash);
            std::mem::discriminant(&path.style).hash(&mut hash);
            if let IconStyle::Stroke { width } = path.style {
                width.to_bits().hash(&mut hash);
            }
        }
        Self(Arc::new(IconData {
            id: IconId(next_id(&NEXT_ICON)),
            paths,
            fingerprint: hash.finish(),
        }))
    }

    pub fn id(&self) -> IconId {
        self.0.id
    }

    pub fn paths(&self) -> &[IconPath] {
        &self.0.paths
    }

    pub(crate) fn fingerprint(&self) -> u64 {
        self.0.fingerprint
    }
}

impl PartialEq for Icon {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}

impl Eq for Icon {}
