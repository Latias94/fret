use std::fmt::Write as _;

use fret_render::{
    Icon, IconPath, IconStyle,
    raster::{IconRasterSize, IconRasterizer},
};

use super::{
    path::{Numbers, SPACE},
    xml::{Attributes, Tag, Xml},
};

#[derive(Clone, Copy, Default)]
struct Paint {
    no_stroke: bool,
    no_fill: bool,
}

impl Paint {
    fn inherit(self, attrs: &Attributes<'_>) -> Self {
        let no_paint =
            |name, inherited| match attrs.get(name).map(|value| value.trim_matches(SPACE)) {
                None | Some("inherit") => inherited,
                Some(value) => value == "none",
            };
        Self {
            no_stroke: no_paint("stroke", self.no_stroke),
            no_fill: no_paint("fill", self.no_fill),
        }
    }
}

pub(super) fn centerline(source: &str) -> Result<String, String> {
    let mut xml = Xml::new(source)?;
    let Some(Tag::Start {
        name: "svg",
        attrs,
        empty: false,
    }) = xml.next()?
    else {
        return Err("expected an <svg> root containing centerline geometry".into());
    };
    check_attributes("svg", &attrs)?;
    let mut elements = vec![("svg", Paint::default().inherit(&attrs))];
    let mut path = String::new();
    while let Some(&(parent, inherited)) = elements.last() {
        match xml
            .next()?
            .ok_or_else(|| format!("unclosed <{parent}> element"))?
        {
            Tag::End(name) if name == parent => {
                elements.pop();
            }
            Tag::End(name) => return Err(format!("expected </{parent}>, found </{name}>")),
            Tag::Start { name, attrs, empty } => {
                if !matches!(parent, "svg" | "g") {
                    return Err(format!("<{parent}> cannot contain SVG elements"));
                }
                if name == "svg" {
                    return Err("nested <svg> viewports are unsupported".into());
                }
                check_attributes(name, &attrs)?;
                let paint = inherited.inherit(&attrs);
                if name != "g" {
                    if !paint.no_stroke {
                        let shape = geometry(name, &attrs)
                            .ok_or_else(|| format!("invalid <{name}> geometry"))?;
                        if !path.is_empty() {
                            path.push(' ');
                        }
                        if shape.starts_with('m') && !path.is_empty() {
                            path.push_str("M0 0 ");
                        }
                        path.push_str(&shape);
                    } else if !paint.no_fill {
                        return Err(format!("fill-only <{name}> geometry is unsupported"));
                    }
                }
                if !empty {
                    elements.push((name, paint));
                }
            }
        }
    }
    if xml.next()?.is_some() {
        return Err("unexpected element after </svg>".into());
    }
    if path.is_empty() {
        return Err("SVG contains no centerline geometry".into());
    }
    verify_centerline(&path)?;
    Ok(path)
}

fn verify_centerline(path: &str) -> Result<(), &'static str> {
    let icon = Icon::new([IconPath::new(
        path.to_owned(),
        IconStyle::Stroke { width: 2.0 },
    )]);
    let size = IconRasterSize::new(&icon, Icon::DEFAULT_VIEW_BOX, [2.0; 2], 256)
        .ok_or("invalid centerline view box")?;
    if !IconRasterizer::default().render(&icon, size, &mut Default::default()) {
        return Err("SVG centerline is malformed or does not render on the 24 by 24 grid");
    }
    Ok(())
}

fn check_attributes(name: &str, attrs: &Attributes<'_>) -> Result<(), String> {
    let geometry: &[_] = match name {
        "svg" => {
            if attrs
                .get("xmlns")
                .is_some_and(|&namespace| namespace != "http://www.w3.org/2000/svg")
            {
                return Err("expected the SVG namespace".into());
            }
            if !on_icon_grid(attrs) {
                return Err("expected viewBox=\"0 0 24 24\" or a 24 by 24 viewport".into());
            }
            &["xmlns", "viewBox", "width", "height", "version"]
        }
        "g" => &[],
        "path" => &["d"],
        "line" => &["x1", "y1", "x2", "y2"],
        "circle" => &["cx", "cy", "r"],
        "rect" => &["x", "y", "width", "height", "rx", "ry"],
        "polyline" | "polygon" => &["points"],
        _ => return Err(format!("unsupported SVG element <{name}>")),
    };
    let presentation = [
        "fill",
        "stroke",
        "stroke-width",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "id",
        "class",
        "role",
    ];
    for &attr in attrs.keys() {
        if !geometry.contains(&attr)
            && !presentation.contains(&attr)
            && !attr.starts_with("aria-")
            && !attr.starts_with("data-")
        {
            return Err(format!("unsupported SVG attribute {attr:?} on <{name}>"));
        }
    }
    Ok(())
}

fn on_icon_grid(attrs: &Attributes<'_>) -> bool {
    let Some(view_box) = attrs.get("viewBox") else {
        return ["width", "height"]
            .into_iter()
            .all(|name| attrs.get(name).and_then(|value| length(value)) == Some(24.0));
    };
    let mut input = Numbers(view_box.trim_matches(SPACE));
    for (index, coordinate) in [0.0, 0.0, 24.0, 24.0].into_iter().enumerate() {
        if (index > 0 && !input.separator()) || input.number() != Some(coordinate) {
            return false;
        }
    }
    input.0.is_empty()
}

fn length(value: &str) -> Option<f32> {
    let value = value.trim_matches(SPACE);
    let mut input = Numbers(value.strip_suffix("px").unwrap_or(value));
    let length = input.number()?;
    input.0.is_empty().then_some(length)
}

fn coordinate(attrs: &Attributes<'_>, name: &str) -> Option<f32> {
    length(attrs.get(name).unwrap_or(&"0"))
}

fn geometry(name: &str, attrs: &Attributes<'_>) -> Option<String> {
    match name {
        "path" => {
            let data = attrs.get("d")?.trim_matches(SPACE);
            data.starts_with(['M', 'm'])
                .then(|| data.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
        }
        "line" => {
            let [x1, y1, x2, y2] = ["x1", "y1", "x2", "y2"].map(|name| coordinate(attrs, name));
            Some(format!("M{} {} L{} {}", x1?, y1?, x2?, y2?))
        }
        "circle" => {
            let x = coordinate(attrs, "cx")?;
            let y = coordinate(attrs, "cy")?;
            let radius = length(attrs.get("r")?)?;
            let right = x + radius;
            let left = x - radius;
            if radius <= 0.0 || !right.is_finite() || !left.is_finite() {
                return None;
            }
            Some(format!(
                "M{right} {y} A{radius} {radius} 0 1 1 {left} {y} A{radius} {radius} 0 1 1 {right} {y} Z"
            ))
        }
        "rect" => rectangle(attrs),
        "polyline" | "polygon" => point_path(attrs.get("points")?, name == "polygon"),
        _ => None,
    }
}

fn rectangle(attrs: &Attributes<'_>) -> Option<String> {
    let x = coordinate(attrs, "x")?;
    let y = coordinate(attrs, "y")?;
    let width = length(attrs.get("width")?)?;
    let height = length(attrs.get("height")?)?;
    let right = x + width;
    let bottom = y + height;
    let rx = length(attrs.get("rx").or_else(|| attrs.get("ry")).unwrap_or(&"0"))?;
    let ry = length(attrs.get("ry").or_else(|| attrs.get("rx")).unwrap_or(&"0"))?;
    if width <= 0.0
        || height <= 0.0
        || rx < 0.0
        || ry < 0.0
        || !right.is_finite()
        || !bottom.is_finite()
    {
        return None;
    }
    if rx == 0.0 || ry == 0.0 {
        return Some(format!("M{x} {y} H{right} V{bottom} H{x} Z"));
    }
    let rx = rx.min(width / 2.0);
    let ry = ry.min(height / 2.0);
    let arc = format!("A{rx} {ry} 0 0 1");
    let left_tangent = x + rx;
    let right_tangent = right - rx;
    let top_tangent = y + ry;
    let bottom_tangent = bottom - ry;
    Some(format!(
        "M{left_tangent} {y} H{right_tangent} {arc} {right} {top_tangent} \
         V{bottom_tangent} {arc} {right_tangent} {bottom} H{left_tangent} \
         {arc} {x} {bottom_tangent} V{top_tangent} {arc} {left_tangent} {y} Z"
    ))
}

fn point_path(points: &str, closed: bool) -> Option<String> {
    let mut points = Numbers(points.trim_matches(SPACE));
    let [x, y] = points.point()?;
    let mut path = format!("M{x} {y}");
    let mut count = 1;
    while !points.0.is_empty() {
        points.separator();
        let [x, y] = points.point()?;
        write!(path, " L{x} {y}").ok()?;
        count += 1;
    }
    if count < if closed { 3 } else { 2 } {
        return None;
    }
    if closed {
        path.push_str(" Z");
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(path: &str) -> Vec<u8> {
        let icon = Icon::new([IconPath::new(
            path.to_owned(),
            IconStyle::Stroke { width: 1.0 },
        )]);
        let size = IconRasterSize::new(&icon, Icon::DEFAULT_VIEW_BOX, [2.0; 2], 256).unwrap();
        let mut image = Default::default();
        assert!(
            IconRasterizer::default().render(&icon, size, &mut image),
            "{path}"
        );
        image.data
    }

    #[test]
    fn converted_shapes_render_their_centerlines() {
        for (element, expected) in [
            ("<line x2='24' y2='24'/>", "M0 0 24 24"),
            (
                "<circle cx='12' cy='12' r='4'/>",
                "M16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0Z",
            ),
            ("<rect x='2' y='3' width='10' height='7'/>", "M2 3h10v7H2Z"),
            (
                "<rect x='2' y='3' width='10' height='6' ry='4'/>",
                "M6 3H8a4 3 0 0 1 4 3 4 3 0 0 1-4 3H6a4 3 0 0 1-4-3 4 3 0 0 1 4-3Z",
            ),
            ("<polyline points='2 2, 6 3, 8 7'/>", "M2 2 6 3 8 7"),
            ("<polygon points='2,2 6,3 8,7'/>", "M2 2 6 3 8 7Z"),
            (
                "<g><path d='M2 5L6 8'/><path d='m12 13\n4-6'/></g>",
                "M2 5L6 8 M12 13l4-6",
            ),
        ] {
            let path =
                centerline(&format!("<svg width='24px' height='24'>{element}</svg>")).unwrap();
            assert_eq!(mask(&path), mask(expected), "{element}");
        }
    }

    #[test]
    fn rejects_malformed_or_unrepresentable_geometry() {
        for (svg, diagnostic) in [
            ("<svg viewBox='0 0 16 24'><line/></svg>", "viewBox"),
            (
                "<svg viewBox='0 0 24 24'><g transform='scale(2)'><line/></g></svg>",
                "transform",
            ),
            ("<svg viewBox='0 0 24 24'><ellipse/></svg>", "<ellipse>"),
            (
                "<svg viewBox='0 0 24 24'><path d='M2 2 A4 4 0 2 0 5 5'/></svg>",
                "SVG centerline",
            ),
            (
                "<svg viewBox='0 0 24 24'><path d='M2 2 L1e99 6'/></svg>",
                "SVG centerline",
            ),
            (
                "<svg viewBox='0 0 24 24'><polyline points='2,2 6,7,'/></svg>",
                "invalid <polyline>",
            ),
            (
                "<svg viewBox='0 0 24 24'><rect width='3' height='2' rx='-2'/></svg>",
                "invalid <rect>",
            ),
            (
                "<svg viewBox='0 0 24 24'><path d='M2 2 L5 5'></svg>",
                "expected </path>",
            ),
            (
                "<svg viewBox='0 0 24 24'><path d='M2 2 L5 5' d='M4 4 L9 9'/></svg>",
                "duplicate",
            ),
            (
                "<!DOCTYPE svg><svg viewBox='0 0 24 24' />",
                "unsupported XML",
            ),
        ] {
            let error = centerline(svg).unwrap_err();
            assert!(error.contains(diagnostic), "{svg}: {error}");
        }
    }
}
