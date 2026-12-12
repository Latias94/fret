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

    /// Decodes a monochrome SVG icon document containing one or more `<path>` elements.
    ///
    /// Supports `viewBox`, `fill`, `fill-rule`, `stroke`, `stroke-width`, `stroke-linecap`,
    /// and `stroke-linejoin` on `<svg>` and `<path>`, with per-path attributes overriding
    /// `<svg>` defaults. Returns `None` if the input is malformed, exceeds safety limits,
    /// or has no drawable `<path d="...">` geometry.
    #[must_use]
    pub fn from_svg_bytes(bytes: &[u8]) -> Option<Self> {
        const MAX_SVG_BYTES: usize = 256 * 1024;
        const MAX_PATHS: usize = 256;
        if bytes.is_empty() || bytes.len() > MAX_SVG_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let (svg_attrs, mut cursor) = find_svg_tag(text, "<svg")?;
        let view_box = svg_attr(svg_attrs, "viewBox")
            .and_then(parse_svg_view_box)
            .unwrap_or(Self::DEFAULT_VIEW_BOX);
        let root_style = SvgPaintAttrs::parse(svg_attrs, SvgPaintAttrs::default());

        let mut paths = Vec::new();
        while let Some((attrs, rest)) = find_svg_tag(cursor, "<path") {
            cursor = rest;
            let Some(data) = svg_attr(attrs, "d").filter(|d| !d.trim().is_empty()) else {
                continue;
            };
            if paths.len() >= MAX_PATHS {
                return None;
            }
            let paint = SvgPaintAttrs::parse(attrs, root_style);
            let Some(path) = paint.to_icon_path(data.trim()) else {
                continue;
            };
            paths.push(path);
        }
        if paths.is_empty() {
            return None;
        }
        let uniform_paint = paths.first().and_then(|first| {
            paths
                .iter()
                .all(|path| {
                    path.style == first.style
                        && path.line_cap == first.line_cap
                        && path.line_join == first.line_join
                })
                .then(|| PathPaint {
                    stroke_width: match first.style {
                        IconStyle::Stroke { width } => {
                            Some(if width.is_finite() { width } else { 0.0 })
                        }
                        _ => None,
                    },
                    even_odd_fill: first.style == IconStyle::EvenOddFill,
                    line_cap: first.line_cap,
                    line_join: first.line_join,
                    property_paths: true,
                })
        });
        let mut icon = Self::new(paths).with_view_box(view_box);
        if let Some(paint) = uniform_paint {
            icon.paint = paint;
        }
        Some(icon)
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

#[derive(Clone, Copy, Default)]
struct SvgPaintAttrs<'a> {
    fill: Option<&'a str>,
    fill_rule: Option<&'a str>,
    stroke: Option<&'a str>,
    stroke_width: Option<f32>,
    line_cap: Option<StrokeLineCap>,
    line_join: Option<StrokeLineJoin>,
}

impl<'a> SvgPaintAttrs<'a> {
    fn parse(attrs: &'a str, base: Self) -> Self {
        let fill = svg_attr(attrs, "fill").or(base.fill);
        let fill_rule = svg_attr(attrs, "fill-rule").or(base.fill_rule);
        let stroke = svg_attr(attrs, "stroke").or(base.stroke);
        let stroke_width = svg_attr(attrs, "stroke-width")
            .and_then(|value| {
                value
                    .trim()
                    .strip_suffix("px")
                    .unwrap_or(value.trim())
                    .parse::<f32>()
                    .ok()
            })
            .filter(|w| w.is_finite() && *w >= 0.0)
            .or(base.stroke_width);
        let line_cap = svg_attr(attrs, "stroke-linecap")
            .and_then(|value| match value.trim() {
                "butt" => Some(StrokeLineCap::Butt),
                "round" => Some(StrokeLineCap::Round),
                "square" => Some(StrokeLineCap::Square),
                _ => None,
            })
            .or(base.line_cap);
        let line_join = svg_attr(attrs, "stroke-linejoin")
            .and_then(|value| match value.trim() {
                "miter" => Some(StrokeLineJoin::Miter),
                "round" => Some(StrokeLineJoin::Round),
                "bevel" => Some(StrokeLineJoin::Bevel),
                _ => None,
            })
            .or(base.line_join);
        Self {
            fill,
            fill_rule,
            stroke,
            stroke_width,
            line_cap,
            line_join,
        }
    }

    fn to_icon_path(self, data: &str) -> Option<IconPath> {
        let has_stroke = self
            .stroke
            .is_some_and(|value| !value.trim().eq_ignore_ascii_case("none"));
        if has_stroke {
            let width = self.stroke_width.unwrap_or(1.0);
            if width > 0.0 {
                return Some(
                    IconPath::new(data.to_owned(), IconStyle::Stroke { width }).with_stroke_style(
                        self.line_cap.unwrap_or_default(),
                        self.line_join.unwrap_or_default(),
                    ),
                );
            }
        }
        if self
            .fill
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("none"))
        {
            return None;
        }
        let style = if self
            .fill_rule
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("evenodd"))
        {
            IconStyle::EvenOddFill
        } else {
            IconStyle::Fill
        };
        Some(IconPath::new(data.to_owned(), style))
    }
}

fn find_svg_tag<'a>(mut cursor: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let tag_bytes = tag.as_bytes();
    while !cursor.is_empty() {
        let lt = cursor.find('<')?;
        let rest = cursor.get(lt..)?;
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            let end = after_comment.find("-->")?;
            cursor = after_comment.get(end + 3..)?;
            continue;
        }
        if rest.as_bytes().starts_with(tag_bytes) {
            let after_tag = rest.get(tag.len()..)?;
            let next = after_tag.as_bytes().first().copied()?;
            if next.is_ascii_whitespace() || next == b'>' || next == b'/' {
                let close = find_tag_close(after_tag)?;
                let attrs = after_tag.get(..close)?;
                let tail = after_tag.get(close + 1..)?;
                return Some((attrs, tail));
            }
        }
        cursor = rest.get(1..)?;
    }
    None
}

fn find_tag_close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
    }
    None
}

fn svg_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let key = &bytes[start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            i = i.saturating_add(1);
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = *bytes.get(i)?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let val = attrs.get(val_start..i)?;
        i += 1;
        if key == name_bytes {
            return Some(val);
        }
    }
    None
}

fn parse_svg_view_box(value: &str) -> Option<Rect> {
    let mut nums = value
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f32>().ok());
    let x = nums.next()??;
    let y = nums.next()??;
    let w = nums.next()??;
    let h = nums.next()??;
    if nums.next().is_some() || w <= 0.0 || h <= 0.0 || !(x + w).is_finite() || !(y + h).is_finite()
    {
        return None;
    }
    Some(Rect::new(x, y, w, h))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_svg_bytes_decodes_view_box_stroke_fill_rule_and_overrides() {
        let svg = br#"<!-- <svg viewBox="0 0 1 1"><path d="M0 0"/></svg> -->
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5px" stroke-linecap="square" stroke-linejoin="bevel">
                <path d="M2 2 L18 18"/>
                <path d="M4 16 L16 4" stroke="none" fill="currentColor" fill-rule="evenodd"/>
            </svg>"#;
        let icon = Icon::from_svg_bytes(svg).expect("valid SVG icon");
        assert_eq!(icon.view_box(), Rect::new(0.0, 0.0, 20.0, 20.0));
        assert_eq!(icon.paths().len(), 2);
        assert_eq!(icon.paths()[0].data, "M2 2 L18 18");
        assert_eq!(icon.paths()[0].style, IconStyle::Stroke { width: 1.5 });
        assert_eq!(icon.paths()[0].line_cap, StrokeLineCap::Square);
        assert_eq!(icon.paths()[0].line_join, StrokeLineJoin::Bevel);
        assert_eq!(icon.paths()[1].data, "M4 16 L16 4");
        assert_eq!(icon.paths()[1].style, IconStyle::EvenOddFill);
    }

    #[test]
    fn from_svg_bytes_multi_path_uniform_supports_override_and_mixed_preserves_paths() {
        let uniform =
            br#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5">
            <path d="M4 12 H20"/><path d="M12 4 V20"/>
        </svg>"#;
        let mut icon = Icon::from_svg_bytes(uniform).expect("uniform multi-path icon");
        assert!(icon.set_stroke_width(2.25));
        assert!(
            icon.paths()
                .iter()
                .all(|path| path.style == IconStyle::Stroke { width: 2.25 })
        );

        let mixed = br#"<svg viewBox="0 0 24 24" fill="currentColor">
            <path d="M4 4 H10 V10 H4 Z"/>
            <path d="M12 12 L20 20" fill="none" stroke="currentColor" stroke-width="2"/>
        </svg>"#;
        let mut mixed_icon = Icon::from_svg_bytes(mixed).expect("mixed multi-path icon");
        assert!(!mixed_icon.set_stroke_width(3.0));
        assert_eq!(mixed_icon.paths()[0].style, IconStyle::Fill);
        assert_eq!(
            mixed_icon.paths()[1].style,
            IconStyle::Stroke { width: 2.0 }
        );
    }

    #[test]
    fn from_svg_bytes_rejects_malformed_empty_commented_and_oversized() {
        assert!(Icon::from_svg_bytes(b"").is_none());
        assert!(Icon::from_svg_bytes(b"\xff\xfe").is_none());
        assert!(Icon::from_svg_bytes(b"<svgx><path d='M0 0'/></svgx>").is_none());
        assert!(Icon::from_svg_bytes(b"<svg><!-- <path d='M0 0'/> --></svg>").is_none());
        assert!(
            Icon::from_svg_bytes(b"<svg><path fill='none' stroke='none' d='M0 0'/></svg>")
                .is_none()
        );
        let oversized = vec![b' '; 256 * 1024 + 1];
        assert!(Icon::from_svg_bytes(&oversized).is_none());
    }
}
