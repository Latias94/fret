use std::f64::consts::{PI, TAU};

use fret_core::layout::Length;
use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, UiValue};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode, Expr},
    decode_string_literal,
};

use super::{
    DUPLICATE_RTL_FLIP, RTL_FLIP_HINT, SkinLint,
    cascade::{NodeStyles, StyleIndex},
    not_rendered, text,
};

impl<'a> SkinLint<'a> {
    pub(super) fn rtl_icons(
        &mut self,
        siblings: &'a [BlueprintNode],
        index: &StyleIndex<'a>,
        rtl_branch: Option<bool>,
        forced_ltr: bool,
    ) {
        let mut otherwise = rtl_branch;
        for node in siblings {
            let branch = match node.tag.as_str() {
                "if" | "else-if" => {
                    let outer = if node.tag == "if" {
                        rtl_branch
                    } else {
                        otherwise
                    };
                    let guard = direction_guard(node.arg(0));
                    otherwise = guard.map(|rtl| !rtl).or(outer);
                    guard.or(outer)
                }
                "else" => otherwise,
                _ => rtl_branch,
            };
            let ltr = match text(node.prop("direction")) {
                Some("ltr") => true,
                Some("rtl") => false,
                _ => forced_ltr,
            };
            if node.tag == "icon" && !not_rendered(node) {
                let styles = index.for_node(node);
                self.subpixel_icon_stroke(node, &styles);
                let effective_ltr = match text(styles.definite_property("direction")) {
                    Some("ltr") => true,
                    Some("rtl") => false,
                    _ => ltr,
                };
                if !effective_ltr && branch != Some(false) {
                    for rotation in styles
                        .rtl_rotation_rules()
                        .filter(|entry| literal_half_turn(entry))
                    {
                        self.duplicate_rtl_flip(rotation, false);
                    }
                    if let Some(rotation) = styles.mirrored_rtl_rotation()
                        && (branch == Some(true) && literal_half_turn(rotation)
                            || rtl_ternary(rotation))
                    {
                        let can_remove_inline = literal_half_turn(rotation) && branch == Some(true)
                            || rtl_ternary_parts(rotation).is_some_and(|(_, ltr)| zero_angle(ltr));
                        self.duplicate_rtl_flip(rotation, can_remove_inline);
                    }
                }
            }
            self.rtl_icons(&node.children, index, branch, ltr);
        }
    }

    fn duplicate_rtl_flip(&mut self, rotation: &BlueprintEntry, can_remove_inline: bool) {
        use crate::machine_fix::lint_edits;

        let mut issue = self.warning(
            rotation.span,
            DUPLICATE_RTL_FLIP,
            "this icon combines mirror-rtl with a half-turn in RTL",
            RTL_FLIP_HINT,
        );
        if let Some(root) = self.fixes.root(self.blueprint, rotation.span) {
            let edits = lint_edits::rtl_rotation(&root, rotation.span, can_remove_inline);
            if !edits.is_empty() {
                issue.fix = Some("Remove the redundant RTL rotation".into());
                lint_edits::set_edits(&mut issue, edits);
            }
        }
        self.warn_once(issue);
    }

    fn subpixel_icon_stroke(&mut self, node: &BlueprintNode, styles: &NodeStyles<'_, '_>) {
        let width = node
            .prop("width")
            .or_else(|| styles.definite_property("width"))
            .and_then(px_literal);
        let height = node
            .prop("height")
            .or_else(|| styles.definite_property("height"))
            .and_then(px_literal);
        let Some(min_size) = (match (width, height) {
            (Some(w), Some(h)) => Some(w.min(h)),
            (Some(v), None) | (None, Some(v)) => Some(v),
            (None, None) => None,
        }) else {
            return;
        };
        if !min_size.is_finite() || min_size <= 0.0 || min_size > 16.0 {
            return;
        }
        let Some(stroke_entry) = node
            .prop("stroke-width")
            .or_else(|| styles.definite_property("stroke-width"))
        else {
            return;
        };
        let Some(stroke) = numeric_literal(stroke_entry) else {
            return;
        };
        if !stroke.is_finite() || stroke <= 0.0 {
            return;
        }
        let Some((vb_w, vb_h)) = resolve_view_box(
            node.prop("view-box")
                .or_else(|| styles.definite_property("view-box")),
        ) else {
            return;
        };
        let scale = match (width, height) {
            (Some(w), Some(h)) => (w / vb_w).min(h / vb_h),
            (Some(w), None) => w / vb_w,
            (None, Some(h)) => h / vb_h,
            (None, None) => return,
        };
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let physical = stroke * scale;
        if physical < 1.0 - 1e-6 {
            self.warn_once(self.warning(
                stroke_entry.span,
                "W129_SUBPIXEL_INLINE_ICON_STROKE",
                format!(
                    "inline icon at {min_size}px paints a {physical:.2}px stroke at 1x DPI without view-box compensation"
                ),
                "route through `@fret-ui/icons` `Icon` (`stroke * 24 / size`), raise `stroke-width`, or set an explicit `view-box` matching the icon size",
            ));
        }
    }
}

fn px_literal(entry: &BlueprintEntry) -> Option<f64> {
    match &entry.value {
        PropExpr::Literal(UiValue::Length(Length::Px(px))) if px.is_finite() => {
            Some(f64::from(*px))
        }
        _ => numeric_literal(entry),
    }
}

fn numeric_literal(entry: &BlueprintEntry) -> Option<f64> {
    let PropExpr::Literal(value) = &entry.value else {
        return None;
    };
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|v| v as f64))
        .or_else(|| value.as_u64().map(|v| v as f64))
        .filter(|value| value.is_finite())
}

fn resolve_view_box(entry: Option<&BlueprintEntry>) -> Option<(f64, f64)> {
    let Some(entry) = entry else {
        return Some((24.0, 24.0));
    };
    match &entry.value {
        PropExpr::Literal(UiValue::Null) => Some((24.0, 24.0)),
        PropExpr::Literal(UiValue::Str(raw)) => parse_view_box_dimensions(raw),
        PropExpr::Literal(UiValue::Vec4([_, _, width, height])) => {
            let (w, h) = (f64::from(*width), f64::from(*height));
            (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
        }
        // Dynamic or unsupported view-box expressions stay unknown instead of assuming 24x24.
        _ => None,
    }
}

fn parse_view_box_dimensions(raw: &str) -> Option<(f64, f64)> {
    let values: Vec<f64> = raw
        .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let [_, _, width, height] = values.as_slice() else {
        return None;
    };
    (width.is_finite() && height.is_finite() && *width > 0.0 && *height > 0.0)
        .then_some((*width, *height))
}

fn expression(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.children()
        .find(|child| Expr::cast(child.clone()).is_some())
}

fn ungroup(mut node: SyntaxNode) -> Option<SyntaxNode> {
    while node.kind() == K::ParenExpr {
        node = expression(&node)?;
    }
    Some(node)
}

fn entry_expression(entry: &BlueprintEntry) -> Option<SyntaxNode> {
    let PropExpr::Expression(source) = &entry.value else {
        return None;
    };
    let parsed = fret_syntax::parse_expr(source);
    parsed
        .is_ok()
        .then(|| ungroup(expression(&parsed.root())?))
        .flatten()
}

fn direction_guard(entry: Option<&BlueprintEntry>) -> Option<bool> {
    rtl_condition(entry_expression(entry?)?)
}

fn rtl_condition(node: SyntaxNode) -> Option<bool> {
    let node = ungroup(node)?;
    if node.kind() != K::BinaryExpr {
        return None;
    }
    let equal = if ast::token(&node, K::EqEq).is_some() {
        true
    } else if ast::token(&node, K::NotEq).is_some() {
        false
    } else {
        return None;
    };
    let mut operands = node
        .children()
        .filter(|child| Expr::cast(child.clone()).is_some());
    let left = ungroup(operands.next()?)?;
    let right = ungroup(operands.next()?)?;
    let (query, literal) = if left.kind() == K::Query {
        (left, right)
    } else {
        (right, left)
    };
    if query.kind() != K::Query
        || !query
            .text()
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .eq(b"$(locale.dir)".iter().copied())
    {
        return None;
    }
    match decode_string_literal(literal.text().trim())?.as_str() {
        "rtl" => Some(equal),
        "ltr" => Some(!equal),
        _ => None,
    }
}

fn rtl_ternary(entry: &BlueprintEntry) -> bool {
    rtl_ternary_parts(entry).is_some_and(|(rtl, _)| half_turn_expr(rtl))
}

fn rtl_ternary_parts(entry: &BlueprintEntry) -> Option<(SyntaxNode, SyntaxNode)> {
    let ternary = entry_expression(entry).filter(|node| node.kind() == K::TernaryExpr)?;
    let mut operands = ternary
        .children()
        .filter(|child| Expr::cast(child.clone()).is_some());
    let then_is_rtl = rtl_condition(operands.next()?)?;
    let yes = ungroup(operands.next()?)?;
    let no = ungroup(operands.next()?)?;
    Some(if then_is_rtl { (yes, no) } else { (no, yes) })
}

fn half_turn_expr(node: SyntaxNode) -> bool {
    angle(node).is_some_and(half_turn)
}

fn zero_angle(node: SyntaxNode) -> bool {
    angle(node).is_some_and(|angle| angle == 0.0)
}

fn angle(node: SyntaxNode) -> Option<f64> {
    if node.kind() == K::PrefixExpr && ast::token(&node, K::Minus).is_some() {
        return angle(ungroup(expression(&node)?)?).map(|value| -value);
    }
    if node.kind() != K::LiteralExpr {
        return None;
    }
    let token = ast::token(&node, K::NumCandidate)?;
    let text = token.text();
    let (number, scale) = [("deg", PI / 180.0), ("rad", 1.0), ("turn", TAU)]
        .into_iter()
        .find_map(|(unit, scale)| text.strip_suffix(unit).map(|number| (number, scale)))
        .unwrap_or((text, 1.0));
    Some(number.parse::<f64>().ok()? * scale)
}

fn literal_half_turn(entry: &BlueprintEntry) -> bool {
    matches!(entry.value, PropExpr::Literal(UiValue::F64(angle)) if half_turn(angle))
}

fn half_turn(angle: f64) -> bool {
    (angle.rem_euclid(TAU) - PI).abs() <= 1e-6
}
