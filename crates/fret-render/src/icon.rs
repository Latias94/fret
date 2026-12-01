//! Shared, immutable SVG path data for monochrome icons.

use std::{
    borrow::Cow,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, atomic::AtomicU64},
};

use crate::draw_list::next_id;

static NEXT_ICON: AtomicU64 = AtomicU64::new(0);

/// Process-unique identity of an immutable icon mask. Clones share an identity.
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
pub struct Icon {
    data: Arc<IconData>,
    stroke_width: f32,
    even_odd_fill: bool,
}

impl Icon {
    pub const VIEW_BOX_SIZE: f32 = 24.0;

    pub fn new(paths: impl Into<Box<[IconPath]>>) -> Self {
        let paths = paths.into();
        let style = match paths.as_ref() {
            [path] => path.style,
            _ => IconStyle::Fill,
        };
        Self {
            data: Self::mask_data(paths),
            stroke_width: match style {
                IconStyle::Stroke { width } => positive_width(width),
                _ => 0.0,
            },
            even_odd_fill: style == IconStyle::EvenOddFill,
        }
    }

    /// Updates the SVG path or paint settings of a single-path icon. `None` keeps the
    /// current value. An empty path clears the geometry, and a nonpositive width
    /// restores the selected fill. A multi-path icon keeps painting its original paths
    /// until a replacement path is supplied. Returns whether the painted paths changed.
    #[must_use]
    pub fn update_single_path(
        &mut self,
        path: Option<&str>,
        stroke_width: Option<f32>,
        even_odd_fill: Option<bool>,
    ) -> bool {
        if let Some(width) = stroke_width {
            self.stroke_width = positive_width(width);
        }
        if let Some(even_odd) = even_odd_fill {
            self.even_odd_fill = even_odd;
        }
        if path.is_none() && self.paths().len() > 1 {
            return false;
        }
        let style = if self.stroke_width > 0.0 {
            IconStyle::Stroke {
                width: self.stroke_width,
            }
        } else if self.even_odd_fill {
            IconStyle::EvenOddFill
        } else {
            IconStyle::Fill
        };

        let previous = self.paths();
        let data = path.unwrap_or_else(|| previous.first().map_or("", |item| item.data.as_ref()));
        let paths = if data.is_empty() {
            if previous.is_empty() {
                return false;
            }
            Box::default()
        } else {
            if matches!(previous, [item] if item.style == style && path.is_none_or(|data| item.data == data))
            {
                return false;
            }
            Box::from([IconPath::new(data.to_owned(), style)])
        };
        self.data = Self::mask_data(paths);
        true
    }

    /// Shares the existing mask identity when a rebuilt icon paints the same paths.
    pub fn reuse_mask(&mut self, previous: &Self) {
        if self.id() != previous.id() && self.paths() == previous.paths() {
            self.data.clone_from(&previous.data);
        }
    }

    fn mask_data(paths: Box<[IconPath]>) -> Arc<IconData> {
        let mut hash = DefaultHasher::new();
        paths.len().hash(&mut hash);
        for path in &paths {
            path.data.hash(&mut hash);
            std::mem::discriminant(&path.style).hash(&mut hash);
            if let IconStyle::Stroke { width } = path.style {
                width.to_bits().hash(&mut hash);
            }
        }
        Arc::new(IconData {
            id: IconId(next_id(&NEXT_ICON)),
            paths,
            fingerprint: hash.finish(),
        })
    }

    pub fn id(&self) -> IconId {
        self.data.id
    }

    pub fn paths(&self) -> &[IconPath] {
        &self.data.paths
    }

    pub(crate) fn fingerprint(&self) -> u64 {
        self.data.fingerprint
    }
}

impl PartialEq for Icon {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
            && self.stroke_width == other.stroke_width
            && self.even_odd_fill == other.even_odd_fill
    }
}

impl Eq for Icon {}

fn positive_width(width: f32) -> f32 {
    if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    }
}
