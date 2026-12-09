//! Shared, immutable SVG path data for monochrome icons.

use std::{
    borrow::Cow,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, atomic::AtomicU64},
};

use crate::{PixelSnap, Rect, TextureFit, draw_list::next_id};

static NEXT_ICON: AtomicU64 = AtomicU64::new(0);

/// Process-unique identity of an immutable icon mask. Clones share an identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IconId(u64);

/// Shape at each end of an open stroked subpath.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StrokeLineCap {
    /// Ends the stroke at the subpath endpoint.
    Butt,
    /// Adds a semicircular cap of the stroke radius.
    #[default]
    Round,
    /// Extends the stroke by half its width past the endpoint.
    Square,
}

/// Shape at the intersection of two stroked segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StrokeLineJoin {
    /// Extends the stroke edges to their intersection, subject to the miter limit.
    Miter,
    /// Rounds the outside of the corner.
    #[default]
    Round,
    /// Connects the outside stroke edges with a straight bevel.
    Bevel,
}

impl StrokeLineJoin {
    /// Maximum miter length as a multiple of the stroke radius.
    pub const MITER_LIMIT: f32 = 4.0;
}

/// How to paint one path in the icon's view box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IconStyle {
    /// Fill using the nonzero winding rule.
    Fill,
    /// Fill using the even-odd rule.
    EvenOddFill,
    /// Stroke in view-box units, with caps and joins specified on the path.
    Stroke {
        /// Full stroke width in view-box units.
        width: f32,
    },
}

/// SVG `d` data and its paint style. Each path contributes to the same tinted mask.
#[derive(Debug, Clone, PartialEq)]
pub struct IconPath {
    /// SVG path commands from the `d` attribute.
    pub data: Cow<'static, str>,
    /// Fill or stroke operation for these commands.
    pub style: IconStyle,
    /// Cap shape at the ends of open stroked subpaths.
    pub line_cap: StrokeLineCap,
    /// Join shape where stroked segments meet.
    pub line_join: StrokeLineJoin,
}

impl IconPath {
    /// Creates a path with round caps and joins.
    pub fn new(data: impl Into<Cow<'static, str>>, style: IconStyle) -> Self {
        Self {
            data: data.into(),
            style,
            line_cap: StrokeLineCap::Round,
            line_join: StrokeLineJoin::Round,
        }
    }

    /// Selects the cap and join for this path's stroke.
    #[must_use]
    pub fn with_stroke_style(mut self, line_cap: StrokeLineCap, line_join: StrokeLineJoin) -> Self {
        self.line_cap = line_cap;
        self.line_join = line_join;
        self
    }

    /// Conservative stroke expansion on either axis, in view-box units.
    #[must_use]
    pub fn stroke_outset(&self) -> f32 {
        let IconStyle::Stroke { width } = self.style else {
            return 0.0;
        };
        let extent = match (self.line_cap, self.line_join) {
            (_, StrokeLineJoin::Miter) => StrokeLineJoin::MITER_LIMIT,
            (StrokeLineCap::Square, _) => std::f32::consts::SQRT_2,
            _ => 1.0,
        };
        (positive_width(width) * 0.5 * extent).min(f32::MAX)
    }
}

#[derive(Debug)]
struct IconData {
    id: IconId,
    view_box: Rect,
    paths: Box<[IconPath]>,
    stroke_outset: f32,
    fingerprint: u64,
}

/// A reusable monochrome icon with an SVG view box, defaulting to `0 0 24 24`.
/// Clone the icon to share its geometry and cached atlas mask across nodes and surfaces.
#[derive(Debug, Clone)]
pub struct Icon {
    data: Arc<IconData>,
    paint: PathPaint,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct PathPaint {
    stroke_width: Option<f32>,
    even_odd_fill: bool,
    line_cap: StrokeLineCap,
    line_join: StrokeLineJoin,
    property_paths: bool,
}

impl PathPaint {
    fn style(self) -> IconStyle {
        if let Some(width) = self.stroke_width {
            IconStyle::Stroke { width }
        } else if self.even_odd_fill {
            IconStyle::EvenOddFill
        } else {
            IconStyle::Fill
        }
    }

    fn matches(self, path: &IconPath) -> bool {
        path.style == self.style()
            && (self.stroke_width.is_none()
                || (path.line_cap, path.line_join) == (self.line_cap, self.line_join))
    }

    fn apply(self, path: &mut IconPath) {
        path.style = self.style();
        (path.line_cap, path.line_join) = if self.stroke_width.is_some() {
            (self.line_cap, self.line_join)
        } else {
            Default::default()
        };
    }
}

impl Icon {
    /// The default SVG view box, spanning `24×24` units from the origin.
    pub const DEFAULT_VIEW_BOX: Rect = Rect::new(0.0, 0.0, 24.0, 24.0);

    /// Creates a monochrome icon from paths in the default view box.
    pub fn new(paths: impl Into<Box<[IconPath]>>) -> Self {
        let paths = paths.into();
        let mut paint = PathPaint::default();
        if let [path] = paths.as_ref() {
            paint = PathPaint {
                stroke_width: match path.style {
                    IconStyle::Stroke { width } => {
                        Some(if width.is_finite() { width } else { 0.0 })
                    }
                    _ => None,
                },
                even_odd_fill: path.style == IconStyle::EvenOddFill,
                line_cap: path.line_cap,
                line_join: path.line_join,
                property_paths: false,
            };
        }
        Self {
            data: Self::mask_data(paths, Self::DEFAULT_VIEW_BOX),
            paint,
        }
    }

    /// Uses the supplied SVG view box. Invalid rectangles leave the view box unchanged.
    #[must_use]
    pub fn with_view_box(mut self, view_box: Rect) -> Self {
        let _ = self.set_view_box(view_box);
        self
    }

    /// Changes the view box and invalidates the shared mask if the rectangle changed.
    #[must_use]
    pub fn set_view_box(&mut self, view_box: Rect) -> bool {
        if view_box == self.view_box()
            || view_box.width <= 0.0
            || view_box.height <= 0.0
            || ![
                view_box.x,
                view_box.y,
                view_box.x + view_box.width,
                view_box.y + view_box.height,
            ]
            .into_iter()
            .all(f32::is_finite)
        {
            return false;
        }
        self.data = Self::mask_data(self.data.paths.clone(), view_box);
        true
    }

    /// Returns the source rectangle in SVG coordinate units.
    pub fn view_box(&self) -> Rect {
        self.data.view_box
    }

    /// Fits the view box in the available destination without stretching.
    #[must_use]
    pub fn fit_rect(&self, bounds: Rect) -> Rect {
        let view_box = self.view_box();
        TextureFit::Contain.fit_rect(bounds, [view_box.width, view_box.height])
    }

    /// Maximum stroke expansion in view-box units.
    pub fn stroke_outset(&self) -> f32 {
        self.data.stroke_outset
    }

    /// Bounds the fitted and optionally pixel-snapped geometry, including stroke overhang.
    #[must_use]
    pub fn paint_bounds(&self, bounds: Rect, snap: Option<PixelSnap>) -> Rect {
        let mut fitted = self.fit_rect(bounds);
        if let Some(snap) = snap {
            fitted = snap.rect(fitted);
        }
        let view_box = self.view_box();
        let outset = self.stroke_outset();
        let pad_x =
            (f64::from(outset) * f64::from(fitted.width) / f64::from(view_box.width)) as f32;
        let pad_y =
            (f64::from(outset) * f64::from(fitted.height) / f64::from(view_box.height)) as f32;
        Rect::new(
            fitted.x - pad_x,
            fitted.y - pad_y,
            fitted.width + 2.0 * pad_x,
            fitted.height + 2.0 * pad_y,
        )
    }

    /// Replaces the path data. All supplied paths share the icon-level paint properties.
    /// Returns whether the painted paths changed.
    #[must_use]
    pub fn set_path_data<'a>(&mut self, paths: impl Iterator<Item = &'a str> + Clone) -> bool {
        let paths = paths.filter(|path| !path.is_empty());
        let previous = self.paths();
        if previous
            .iter()
            .map(|path| path.data.as_ref())
            .eq(paths.clone())
            && previous.iter().all(|path| self.paint.matches(path))
        {
            return false;
        }
        self.paint.property_paths = true;
        let paths = paths
            .map(|data| {
                let mut path = IconPath::new(data.to_owned(), IconStyle::Fill);
                self.paint.apply(&mut path);
                path
            })
            .collect();
        self.data = Self::mask_data(paths, self.view_box());
        true
    }

    /// Sets the stroke width. Zero selects the fill rule. Rejects negative and nonfinite widths.
    #[must_use]
    pub fn set_stroke_width(&mut self, width: f32) -> bool {
        if !width.is_finite() || width < 0.0 {
            return false;
        }
        self.edit_paint(|paint| paint.stroke_width = (width > 0.0).then_some(width))
    }

    /// Selects the icon-level fill rule and reports whether the painted paths changed.
    #[must_use]
    pub fn set_even_odd_fill(&mut self, even_odd: bool) -> bool {
        self.edit_paint(|paint| paint.even_odd_fill = even_odd)
    }

    /// Selects the icon-level stroke cap and reports whether the painted paths changed.
    #[must_use]
    pub fn set_stroke_line_cap(&mut self, cap: StrokeLineCap) -> bool {
        self.edit_paint(|paint| paint.line_cap = cap)
    }

    /// Selects the icon-level stroke join and reports whether the painted paths changed.
    #[must_use]
    pub fn set_stroke_line_join(&mut self, join: StrokeLineJoin) -> bool {
        self.edit_paint(|paint| paint.line_join = join)
    }

    fn edit_paint(&mut self, edit: impl FnOnce(&mut PathPaint)) -> bool {
        let multi_path = self.paths().len() > 1;
        if multi_path && !self.paint.property_paths {
            return false;
        }
        let previous = self.paint;
        edit(&mut self.paint);
        if self.paths().iter().all(|path| self.paint.matches(path)) {
            return multi_path && self.paint != previous;
        }
        let mut paths = self.data.paths.clone();
        for path in &mut paths {
            self.paint.apply(path);
        }
        self.data = Self::mask_data(paths, self.view_box());
        true
    }

    /// Shares the existing mask identity when a rebuilt icon paints the same geometry.
    pub fn reuse_mask(&mut self, previous: &Self) {
        if self.id() != previous.id()
            && self.view_box() == previous.view_box()
            && self.paths() == previous.paths()
        {
            self.data.clone_from(&previous.data);
        }
    }

    fn mask_data(paths: Box<[IconPath]>, view_box: Rect) -> Arc<IconData> {
        let mut hash = DefaultHasher::new();
        hash.write(bytemuck::bytes_of(&view_box));
        paths.len().hash(&mut hash);
        let mut stroke_outset = 0.0_f32;
        for path in &paths {
            path.data.hash(&mut hash);
            std::mem::discriminant(&path.style).hash(&mut hash);
            if let IconStyle::Stroke { width } = path.style {
                width.to_bits().hash(&mut hash);
                path.line_cap.hash(&mut hash);
                path.line_join.hash(&mut hash);
                stroke_outset = stroke_outset.max(path.stroke_outset());
            }
        }
        Arc::new(IconData {
            id: IconId(next_id(&NEXT_ICON)),
            view_box,
            paths,
            stroke_outset,
            fingerprint: hash.finish(),
        })
    }

    /// Returns the cache identity of the current mask geometry.
    pub fn id(&self) -> IconId {
        self.data.id
    }

    /// Borrows the paths in their authored order.
    pub fn paths(&self) -> &[IconPath] {
        &self.data.paths
    }

    pub(crate) fn fingerprint(&self) -> u64 {
        self.data.fingerprint
    }
}

impl PartialEq for Icon {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id() && self.paint == other.paint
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
