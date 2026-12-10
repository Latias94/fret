use fret_core::layout::{Direction, Length};
use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, UiValue, schema::TypeGraph};

use super::{
    SkinLint,
    cascade::{NodeStyles, StyleIndex},
    has_part, literal_bool,
    numeric_direction::machine_readout,
    overlays::{full_height, scroll_view},
    text,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlexAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Default)]
struct LayoutParent {
    flex_axis: Option<FlexAxis>,
    vertical_scroll: bool,
    direction: Option<Direction>,
}

impl LayoutParent {
    fn new(
        node: &BlueprintNode,
        styles: &NodeStyles<'_, '_>,
        display: &str,
        direction: Option<Direction>,
    ) -> Self {
        let flex_axis = if display == "flex" {
            match text(styles.definite_property("flex-direction")) {
                Some("row" | "row-reverse") => Some(FlexAxis::Horizontal),
                Some("column" | "column-reverse") => Some(FlexAxis::Vertical),
                _ => None,
            }
        } else {
            None
        };
        let vertical_scroll = scroll_view(node)
            && matches!(
                keyword(styles, "scroll-axis", "vertical"),
                Some("vertical" | "both")
            )
            && matches!(
                keyword(styles, "scroll-mode", "auto"),
                Some("auto" | "always" | "reserve")
            );
        Self {
            flex_axis,
            vertical_scroll,
            direction,
        }
    }
}

impl<'a> SkinLint<'a> {
    pub(super) fn craft_layout(&mut self, index: &StyleIndex<'a>, types: &TypeGraph) {
        for template in self.blueprint.declarations("template") {
            self.walk_layout(&template.children, index, types, LayoutParent::default());
        }
    }

    fn dead_local_styles(&mut self, styles: &NodeStyles<'_, '_>) {
        for selector in styles.dead_local_selectors() {
            if let Some(name) = selector.as_str() {
                self.warn_once(self.warning(
                    selector.span,
                    "W135_DEAD_PRIVATE_STYLE",
                    format!("private style `{name}` cannot match its owning node"),
                    "remove the rule or target a class or state the node can supply",
                ));
            }
        }
    }

    fn walk_layout(
        &mut self,
        nodes: &'a [BlueprintNode],
        index: &StyleIndex<'a>,
        types: &TypeGraph,
        parent: LayoutParent,
    ) {
        for node in nodes {
            if literal_bool(node.prop("when"), false) {
                continue;
            }
            match node.tag.as_str() {
                "if" | "else-if" if literal_bool(node.arg(0), false) => continue,
                "if" | "else-if" | "else" | "for" | "match" | "match-arm" => {
                    self.walk_layout(&node.children, index, types, parent);
                    continue;
                }
                "slot" if !literal_bool(node.prop("@slot-anchor"), true) => {
                    self.walk_layout(&node.children, index, types, parent);
                    continue;
                }
                "slot" | "virtual-for" | "use" => {
                    self.walk_layout(&node.children, index, types, LayoutParent::default());
                    continue;
                }
                "param" | "state" | "computed" | "out" | "let" | "event" | "provide"
                | "consume" | "on" | "tokens" | "style" => continue,
                tag if tag.starts_with('@')
                    || tag.contains("::")
                    || tag.starts_with(|c: char| c.is_ascii_uppercase()) =>
                {
                    self.walk_layout(&node.children, index, types, LayoutParent::default());
                    continue;
                }
                _ => {}
            }

            let styles = index.for_node(node);
            self.dead_local_styles(&styles);
            match keyword(&styles, "display", "flex") {
                Some("none") => {}
                Some("contents") => self.walk_layout(&node.children, index, types, parent),
                Some(display @ ("flex" | "grid")) => {
                    let direction = layout_direction(node, &styles, parent.direction);
                    self.check_numeric_direction(node, &styles, direction, types);
                    self.check_layout(node, &styles, parent);
                    if !node.children.is_empty() {
                        if display == "flex" {
                            self.check_horizontal_box_full_width_children(node, &styles, index);
                        }
                        let child_parent = LayoutParent::new(node, &styles, display, direction);
                        self.walk_layout(&node.children, index, types, child_parent);
                    }
                }
                _ => self.walk_layout(&node.children, index, types, LayoutParent::default()),
            }
        }
    }

    fn check_numeric_direction(
        &mut self,
        node: &BlueprintNode,
        styles: &NodeStyles<'_, '_>,
        direction: Option<Direction>,
        types: &TypeGraph,
    ) {
        if !matches!(node.tag.as_str(), "text" | "rich_text")
            || forwards_layout(node)
            || literal_bool(node.prop("aria-hidden"), true)
        {
            return;
        }
        let layout_rtl = direction == Some(Direction::Rtl);
        let text_direction = if layout_rtl {
            styles.property_in_rtl("text-direction")
        } else {
            styles.definite_property("text-direction")
        };
        let rtl = match text_direction.map(|entry| &entry.value) {
            Some(PropExpr::Literal(UiValue::Str(value))) => {
                value.as_ref() == "rtl" || value.as_ref() == "inherit" && layout_rtl
            }
            Some(PropExpr::Literal(UiValue::Null)) => layout_rtl,
            None => layout_rtl && !styles.could_supply_in_rtl("text-direction"),
            _ => false,
        };
        if rtl
            && let Some(value) = node
                .prop("value")
                .or_else(|| node.prop("text"))
                .or_else(|| node.prop("label"))
                .or_else(|| node.arg(0))
            && machine_readout(value, types)
        {
            self.warn_once(self.warning(
                value.span,
                "W153_RTL_NUMERIC_DIRECTION",
                "this fixed-order numeric readout resolves to right-to-left text",
                "set `text-direction: \"ltr\"` on the readout to preserve its order",
            ));
        }
    }

    fn check_layout(
        &mut self,
        node: &BlueprintNode,
        styles: &NodeStyles<'_, '_>,
        parent: LayoutParent,
    ) {
        let is_text = matches!(node.tag.as_str(), "text" | "text_input" | "text-input");
        let height =
            if is_text || parent.vertical_scroll || parent.flex_axis == Some(FlexAxis::Vertical) {
                styles.definite_property("height")
            } else {
                None
            };
        let fill = height.filter(|entry| full_height(&entry.value));
        if let Some(entry) = fill
            && is_text
            && text(styles.definite_property("text-box-trim")) == Some("cap-alphabetic")
            && literal_bool(styles.definite_property("clip-children"), true)
        {
            self.warn(
                entry.span,
                "W130_DESCENDER_SELF_CLIP",
                format!("`{}` can clip its glyph descenders with `cap-alphabetic`, `clip-children: true` and `height: 100%`", node.tag),
                "remove `height: 100%` and use `align-self: \"stretch\"` for cross-axis fill in a row",
            );
        }
        if (parent.flex_axis.is_none() && !parent.vertical_scroll)
            || !matches!(
                keyword(styles, "position", "relative"),
                Some("relative" | "sticky")
            )
        {
            return;
        }
        if let Some(entry) = fill.filter(|_| parent.vertical_scroll) {
            self.warn(
                entry.span,
                "W132_VERTICAL_SCROLL_CHILD_HEIGHT",
                "`height: 100%` on a direct child of a vertical `scroll_view` sizes it to the viewport",
                "remove `height: 100%` so the scroll content can size to its contents",
            );
        }
        match parent.flex_axis {
            Some(FlexAxis::Horizontal) if matches!(node.tag.as_str(), "text" | "rich_text") => {
                self.row_text(node, styles);
            }
            Some(FlexAxis::Vertical) => self.fixed_chrome(node, styles, height),
            _ => {}
        }
    }

    fn row_text(&mut self, node: &BlueprintNode, styles: &NodeStyles<'_, '_>) {
        let ellipsis = matches!(
            text(styles.definite_property("text-overflow")),
            Some("ellipsis" | "middle-ellipsis")
        );
        if (ellipsis || explicitly_wraps(styles))
            && can_shrink(styles)
            && !styles.could_supply("min-width", |entry| length(entry) != Some(Length::Auto))
            && !styles.could_supply("width", |entry| length(entry) == Some(Length::Px(0.0)))
        {
            self.warn(
                node.span,
                "W131_ROW_TEXT_MIN_WIDTH",
                "flexible text that wraps or uses ellipsis can overflow a horizontal row with an automatic `min-width`",
                "set `min-width: 0px` on the text so it can shrink within the row",
            );
        }
    }

    fn fixed_chrome(
        &mut self,
        node: &BlueprintNode,
        styles: &NodeStyles<'_, '_>,
        height: Option<&BlueprintEntry>,
    ) {
        let size = match styles.definite_property("flex-basis") {
            Some(entry) if length(entry) == Some(Length::Auto) => height,
            Some(entry) => Some(entry),
            None if !styles.could_supply("flex-basis", |_| true) => height,
            None => None,
        };
        let Some(size) = size.filter(|entry| fixed_length(entry)) else {
            return;
        };
        if is_chrome(node, styles)
            && can_shrink(styles)
            && !styles.could_supply("min-height", |entry| match (length(entry), length(size)) {
                (Some(Length::Px(min)), Some(Length::Px(size))) => min >= size,
                (min, size) => min == size,
            })
        {
            self.warn(
                size.span,
                "W133_FIXED_CHROME_FLEX_SHRINK",
                "this fixed-height header or toolbar can shrink inside a vertical flex container",
                "set `flex-shrink: 0` to preserve the header or toolbar height",
            );
        }
    }

    /// W144: Plain `box`/`row`/`button` defaults to `flex-direction: "row"` (`nowrap`).
    /// Placing a `width: 100%` in-flow child beside siblings crushes or pushes siblings off-screen
    /// (usually caused by forgetting `flex-direction: "column"` / `<col>`).
    fn check_horizontal_box_full_width_children(
        &mut self,
        container: &'a BlueprintNode,
        styles: &NodeStyles<'a, '_>,
        index: &StyleIndex<'a>,
    ) {
        if !matches!(container.tag.as_str(), "box" | "row" | "button")
            || forwards_layout(container)
            || styles.could_supply("flex-direction", |entry| {
                matches!(entry.as_str(), Some("column" | "column-reverse"))
            })
            || styles.could_supply("flex-wrap", |entry| {
                matches!(entry.as_str(), Some("wrap" | "wrap-reverse"))
            })
        {
            return;
        }
        let mut in_flow_siblings = 0usize;
        let mut full_width_children: Vec<&'a BlueprintEntry> = Vec::new();
        for child in &container.children {
            if literal_bool(child.prop("when"), false) {
                continue;
            }
            match child.tag.as_str() {
                "if" | "else-if" | "else" | "for" | "match" | "match-arm" | "slot"
                | "virtual-for" | "use" | "param" | "state" | "computed" | "out" | "let"
                | "event" | "provide" | "consume" | "on" | "tokens" | "style" => continue,
                tag if tag.starts_with('@') => continue,
                _ => {}
            }
            if has_part(child, "content")
                || child.prop("layer").is_some()
                || child.prop("@anchor-to").is_some()
            {
                continue;
            }
            let child_styles = index.for_node(child);
            let display = keyword(&child_styles, "display", "flex");
            if display == Some("none")
                || (display == Some("contents") && contents_is_empty(child, index))
                || child_styles.could_supply("position", |entry| {
                    matches!(entry.as_str(), Some("absolute" | "fixed"))
                })
            {
                continue;
            }
            in_flow_siblings += 1;
            if let Some(width) = child_styles
                .definite_property("width")
                .filter(|entry| full_height(&entry.value))
            {
                full_width_children.push(width);
            }
        }
        if in_flow_siblings < 2 {
            return;
        }
        for width in full_width_children {
            let mut item = self.warning(
                width.span,
                "W144_FULL_WIDTH_CHILD_IN_HORIZONTAL_BOX",
                format!(
                    "`width: 100%` on a flow child beside siblings inside a non-wrapping horizontal `{}` crushes or overflows its siblings",
                    container.tag
                ),
                "add `flex-direction: \"column\"` (or use `col`) on the parent container, or replace `width: 100%` with `flex-grow: 1; min-width: 0px`",
            );
            item.related_spans.push(self.related(
                container.span,
                format!(
                    "Parent `{}` defaults to horizontal `row` layout without wrapping",
                    container.tag
                ),
            ));
            self.warn_once(item);
        }
    }
}

fn contents_is_empty<'a>(wrapper: &'a BlueprintNode, index: &StyleIndex<'a>) -> bool {
    wrapper.children.iter().all(|child| {
        if literal_bool(child.prop("when"), false) {
            return true;
        }
        match child.tag.as_str() {
            "param" | "state" | "computed" | "out" | "let" | "event" | "provide" | "consume"
            | "on" | "tokens" | "style" => true,
            "if" | "else-if" if literal_bool(child.arg(0), false) => true,
            "if" | "else-if" | "else" | "for" | "match" | "match-arm" => {
                contents_is_empty(child, index)
            }
            "slot" | "virtual-for" | "use" => false,
            tag if tag.contains("::")
                || tag.starts_with(|c: char| c.is_ascii_uppercase())
                || forwards_layout(child) =>
            {
                false
            }
            _ => match keyword(&index.for_node(child), "display", "flex") {
                Some("none") => true,
                Some("contents") => contents_is_empty(child, index),
                _ => false,
            },
        }
    })
}

fn layout_direction(
    node: &BlueprintNode,
    styles: &NodeStyles<'_, '_>,
    inherited: Option<Direction>,
) -> Option<Direction> {
    if forwards_layout(node) {
        return None;
    }
    match keyword(styles, "direction", "inherit") {
        Some("ltr") => Some(Direction::Ltr),
        Some("rtl") => Some(Direction::Rtl),
        Some("inherit") if node.prop("layer").is_none() && node.prop("@anchor-to").is_none() => {
            inherited
        }
        _ => None,
    }
}

fn forwards_layout(node: &BlueprintNode) -> bool {
    node.entries.iter().any(|entry| {
        (entry.name.is_none() && entry.as_str() == Some("...rest"))
            || entry.name.as_deref().is_some_and(|name| {
                name.starts_with("@forward:") || name.starts_with("@export-part:")
            })
    }) || node
        .prop("class")
        .is_some_and(|entry| !matches!(entry.value, PropExpr::Literal(_)))
}

fn keyword<'a>(styles: &NodeStyles<'a, '_>, name: &str, default: &'a str) -> Option<&'a str> {
    match styles.definite_property(name) {
        Some(entry) if entry.value == PropExpr::Literal(UiValue::Null) => Some(default),
        Some(entry) => entry.as_str(),
        None if !styles.could_supply(name, |_| true) => Some(default),
        _ => None,
    }
}

fn length(entry: &BlueprintEntry) -> Option<Length> {
    match &entry.value {
        PropExpr::Literal(value) => value.length(),
        _ => None,
    }
}

fn fixed_length(entry: &BlueprintEntry) -> bool {
    matches!(length(entry), Some(Length::Px(n) | Length::Rem(n) | Length::Vw(n) | Length::Vh(n) | Length::Vmin(n) | Length::Vmax(n)) if n > 0.0)
}

fn can_shrink(styles: &NodeStyles<'_, '_>) -> bool {
    !styles.could_supply(
        "flex-shrink",
        |entry| !matches!(length(entry), Some(Length::Px(value)) if value > 0.0),
    )
}

fn explicitly_wraps(styles: &NodeStyles<'_, '_>) -> bool {
    let white_space =
        |entry: &BlueprintEntry| matches!(entry.as_str(), Some("normal" | "pre-wrap" | "pre-line"));
    let wrap = |entry: &BlueprintEntry| literal_bool(Some(entry), true);
    !styles.could_supply("wrap", |entry| !wrap(entry))
        && !styles.could_supply("white-space", |entry| !white_space(entry))
        && (literal_bool(styles.definite_property("wrap"), true)
            || styles
                .definite_property("white-space")
                .is_some_and(white_space)
            || matches!(
                text(styles.definite_property("overflow-wrap")),
                Some("anywhere" | "break-word")
            ))
}

fn is_chrome(node: &BlueprintNode, styles: &NodeStyles<'_, '_>) -> bool {
    matches!(
        text(styles.definite_property("role")),
        Some("toolbar" | "menubar" | "columnheader")
    ) || ["header", "toolbar"]
        .into_iter()
        .any(|name| has_part(node, name))
        || text(node.prop("@handle"))
            .into_iter()
            .chain(
                text(styles.definite_property("class"))
                    .into_iter()
                    .flat_map(str::split_whitespace),
            )
            .any(|name| matches!(name.rsplit(['-', '_']).next(), Some("header" | "toolbar")))
}
