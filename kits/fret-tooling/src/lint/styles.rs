use fret_core::{NodeStyle, layout::Length};
use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue, ValueKind,
    schema::{Members, Type, TypeGraph},
};
use fret_syntax::{SyntaxKind as K, decode_string_literal};

use crate::{
    compiler_diagnostics::{Palettes, palette_package},
    semantic::index::{key, trimmed},
};

use super::{
    SkinLint,
    cascade::{Collision, NodeStyles, StyleIndex},
    descendants, literal_bool, not_rendered, text,
};

const SCROLL_PROPS: &[&str] = &["overscroll-behavior", "scroll-axis"];
const MOTION_PROPS: &[&str] = &[
    "opacity",
    "transform",
    "translate-x",
    "translate-y",
    "translate-z",
    "scale",
    "scale-x",
    "scale-y",
    "rotation",
    "rotate-x",
    "rotate-y",
    "skew-x",
    "skew-y",
];

impl<'a> SkinLint<'a> {
    pub(super) fn state_override(&mut self, collision: Collision<'_>) {
        let properties = collision.properties.join("`, `");
        let mut item = self.warning(
            collision.later.span,
            "W112_SAME_TIER_STATE_OVERRIDE",
            format!("this same-tier rule can override `{}` paint (`{properties}`)", collision.state),
            "guard the generic rule against the protected state, or put the higher-priority or combined state last",
        );
        item.related_spans = vec![
            self.related(
                collision.earlier.span,
                format!("The intended `{}` paint is declared here", collision.state),
            ),
            self.related(collision.later.span, "This rule wins by source order"),
        ];
        self.diagnostics.push(item);
    }

    pub(super) fn closed_motion(
        &mut self,
        part: &BlueprintNode,
        styles: &NodeStyles<'_, '_>,
        overlay: bool,
    ) {
        let rules: Vec<_> = styles
            .matching_rules()
            .flat_map(|(rule, selector)| {
                selector
                    .presence_poses()
                    .filter(|pose| pose.could_match_on(part))
                    .map(move |pose| (rule, pose))
            })
            .collect();
        for (rule, selector) in &rules {
            let phase = if selector.state("ending") {
                ":ending"
            } else if selector.state("starting") {
                ":starting"
            } else if overlay && selector.data_state("open") {
                "[data-state=\"open\"]"
            } else {
                continue;
            };
            let conditions = selector.without_presence();
            let opposite = if phase == ":ending" {
                "starting"
            } else {
                "ending"
            };
            let missing: Vec<_> = MOTION_PROPS
                .iter()
                .copied()
                .filter(|&name| {
                    rule.property(name).is_some()
                        && !styles.has_fixed_property(name)
                        && styles.has_transition_in_pose(name, selector)
                        && !rules.iter().any(|(other, candidate)| {
                            (candidate.data_state("closed")
                                || !overlay && candidate.state(opposite))
                                && other.property(name).is_some()
                                && (conditions.implies(&candidate.without_presence())
                                    || candidate.without_presence().matches_on(part))
                        })
                })
                .collect();
            if !missing.is_empty() {
                let baseline = if overlay {
                    "`[data-state=\"closed\"]`".to_owned()
                } else {
                    format!("`:{opposite}`")
                };
                let mut item = self.warning(
                    rule.node.span,
                    "W117_MISSING_CLOSED_MOTION_STATE",
                    format!("`{phase}` animates {} without a matching {baseline} baseline on this retained part", missing.join(", ")),
                    "declare the opposite pose on the same panel or recycled item so it can animate in both directions",
                );
                item.related_spans
                    .push(self.related(part.span, "The retained part that uses this motion rule"));
                self.warn_once(item);
            }
        }
    }

    pub(super) fn scroll_properties(&mut self, node: &BlueprintNode) {
        if plain_primitive(node) {
            for &name in SCROLL_PROPS {
                if let Some(prop) = node.prop(name)
                    && self.ineffective_scroll_prop(node, name)
                {
                    self.scroll_warning(prop.span, name);
                }
            }
        }
    }

    fn scroll_warning(&mut self, span: SourceSpan, name: &str) {
        self.warn(
            span,
            "W104_INEFFECTIVE_SCROLL_PROP",
            format!("`{name}` is authored on a non-scrolling primitive"),
            "switch the container to scroll_view or remove the no-op scroll property",
        );
    }

    fn ineffective_scroll_prop(&self, node: &BlueprintNode, name: &str) -> bool {
        if text(node.prop("scroll-mode")) == Some("never") {
            return true;
        }
        // Core can scroll a primitive when an axis is authored and it has something to scroll.
        if name == "scroll-axis" {
            return node
                .children
                .iter()
                .all(|child| matches!(child.tag.as_str(), "style" | "on"))
                && node.tag == "box"
                && node.arg(0).is_none();
        }
        node.prop("scroll-axis").is_none()
            && !self
                .matching_styles(node)
                .any(|style| style_prop(style, "scroll-axis").is_some())
    }

    pub(super) fn shared_styles(&mut self, palettes: &Palettes) {
        let nodes: Vec<_> = descendants(&self.blueprint.declarations)
            .filter(|node| {
                node.prop("class").is_some()
                    || node.entries.iter().any(|entry| {
                        entry
                            .name
                            .as_deref()
                            .is_some_and(|name| name.starts_with("class:"))
                    })
            })
            .collect();
        for style in self.blueprint.declarations("style") {
            let Some(selector) = single_selector(style) else {
                continue;
            };
            if let Some(class) = selector.strip_prefix('.').filter(|class| identifier(class))
                && !style.exported
                && SCROLL_PROPS
                    .iter()
                    .any(|name| style_prop(style, name).is_some())
            {
                let targets: Vec<_> = nodes
                    .iter()
                    .copied()
                    .filter(|node| {
                        node.span.file_id == style.span.file_id && could_have_class(node, class)
                    })
                    .collect();
                let forwarded = descendants(&self.blueprint.declarations).any(|node| {
                    node.span.file_id == style.span.file_id
                        && node.tag == "@root"
                        && could_have_class(node, class)
                });
                if !forwarded && targets.iter().any(|node| has_class(node, class)) {
                    for &name in SCROLL_PROPS {
                        if let Some(prop) = style_prop(style, name)
                            && targets.iter().all(|node| {
                                plain_primitive(node) && self.ineffective_scroll_prop(node, name)
                            })
                        {
                            self.scroll_warning(prop.span, name);
                        }
                    }
                }
            }
            self.inset_shadow(style, selector, palettes);
        }
    }

    pub(super) fn matching_styles(
        &self,
        node: &'a BlueprintNode,
    ) -> impl Iterator<Item = &'a BlueprintNode> + '_ {
        self.blueprint
            .declarations("style")
            .filter(move |style| {
                style_visible(style, node)
                    && single_selector(style).is_some_and(|selector| {
                        static_selector(selector) && matches_prefix(selector, node)
                    })
            })
            .chain(node.children.iter().filter(|style| {
                style.tag == "style"
                    && style.arg(0).is_none()
                    && style.prop("@predicates").is_none()
            }))
    }

    pub(super) fn property(
        &self,
        node: &'a BlueprintNode,
        name: &str,
    ) -> Option<&'a BlueprintEntry> {
        node.prop(name).or_else(|| {
            let mut entries = self
                .matching_styles(node)
                .filter_map(|style| style_prop(style, name));
            let first = entries.next()?;
            entries
                .all(|entry| entry.value == first.value)
                .then_some(first)
        })
    }

    fn inset_shadow(&mut self, focus: &BlueprintNode, selector: &str, palettes: &Palettes) {
        let Some(prefix) = focus_prefix(selector) else {
            return;
        };
        if style_prop(focus, "inset-shadow-color").is_none()
            && style_prop(focus, "inset-shadow-spread").is_none()
        {
            return;
        }
        let mut resets_x = false;
        let mut resets_y = false;
        let mut replaces_box = false;
        for style in self.blueprint.declarations("style") {
            if styles_share_scope(style, focus) && single_selector(style) == Some(selector) {
                replaces_box |= style_prop(style, "box-shadow").is_some();
                resets_x |= style_prop(style, "inset-shadow-offset-x").is_some();
                resets_y |= style_prop(style, "inset-shadow-offset-y").is_some();
            }
        }
        if replaces_box || (resets_x && resets_y) {
            return;
        }
        let mut recipes = self.blueprint.declarations("style").filter(|style| {
            styles_share_scope(style, focus) && single_selector(style) == Some(prefix)
        });
        let mut leak_x = false;
        let mut leak_y = false;
        let mut related = Vec::new();
        if !recipes.all(|style| {
            let base_resets_x = style_prop(style, "inset-shadow-offset-x").is_some();
            let base_resets_y = style_prop(style, "inset-shadow-offset-y").is_some();
            if let Some(shadow) = style_prop(style, "box-shadow") {
                let (has_x, has_y) = inset_offset_axes(self.blueprint, palettes, shadow, 0);
                let x = has_x && !base_resets_x && !resets_x;
                let y = has_y && !base_resets_y && !resets_y;
                leak_x |= x;
                leak_y |= y;
                if x || y {
                    related.push(self.related(
                        style.span,
                        "The base box-shadow supplies a nonzero inset offset",
                    ));
                }
                return x || y;
            }
            !(base_resets_x && base_resets_y)
        }) || (!leak_x && !leak_y)
        {
            return;
        }
        // A per-node shadow or offset may replace the shared recipe. Warn only if
        // a matching node can inherit it, or the exported style has no local use.
        let mut targets = descendants(&self.blueprint.declarations)
            .filter(|node| style_visible(focus, node) && matches_prefix(prefix, node))
            .peekable();
        if targets.peek().is_some()
            && !targets.any(|node| {
                node.prop("box-shadow").is_none()
                    && ((leak_x && node.prop("inset-shadow-offset-x").is_none())
                        || (leak_y && node.prop("inset-shadow-offset-y").is_none()))
            })
        {
            return;
        }
        let mut item = self.warning(focus.span, "W106_INSET_SHADOW_OFFSET_LEAK",
            format!("`{selector}` can inherit a non-zero offset from its base inset shadow"),
            "reset inset-shadow-offset-x: 0 and inset-shadow-offset-y: 0 in the focus rule so base bevel offsets do not skew the focus ring");
        item.related_spans = related;
        self.diagnostics.push(item);
    }

    /// W130: `text` / `text_input` combining `text-box-trim` + `clip-children: true` + `height: 100%`
    /// can clip glyph descenders (`g`, `j`, `p`, `q`, `y`) against the node's own clip box.
    pub(super) fn descender_self_clip(
        &mut self,
        node: &'a BlueprintNode,
        local: &NodeStyles<'a, '_>,
    ) {
        if !matches!(node.tag.as_str(), "text" | "text_input" | "text-input") || not_rendered(node)
        {
            return;
        }
        let trimmed_metrics = matches!(
            text(local.definite_property("text-box-trim")),
            Some("cap-alphabetic" | "cap-baseline")
        );
        if !trimmed_metrics || !literal_bool(local.definite_property("clip-children"), true) {
            return;
        }
        let Some(height) = local
            .definite_property("height")
            .filter(|entry| is_full_percent_height(&entry.value))
        else {
            return;
        };
        let mut item = self.warning(
            height.span,
            "W130_DESCENDER_SELF_CLIP",
            format!(
                "`{}` combines `text-box-trim` with `clip-children: true` and `height: 100%`, which can clip glyph descenders",
                node.tag
            ),
            "replace `height: 100%` with `align-self: \"stretch\"` or remove `clip-children: true` so glyph descenders are not clipped",
        );
        if height.span != node.span {
            item.related_spans.push(self.related(
                node.span,
                format!("This `{}` node can clip its own descenders", node.tag),
            ));
        }
        self.warn_once(item);
    }

    /// W131: Static Taffy flex/scroll layout traps:
    /// 1. Direct layout child of a vertical `scroll_view` setting percentage `height` (`height: 100%`).
    /// 2. Flexible child (`flex-grow > 0`, no fixed `width`) with `text-overflow: "ellipsis"` inside
    ///    a horizontal flex container omitting `min-width`.
    pub(super) fn taffy_layout_traps(
        &mut self,
        node: &'a BlueprintNode,
        local: &NodeStyles<'a, '_>,
        index: &StyleIndex<'a>,
    ) {
        if not_rendered(node) {
            return;
        }
        if matches!(node.tag.as_str(), "scroll_view" | "scroll-view")
            && text(local.definite_property("scroll-mode")) != Some("never")
            && text(local.definite_property("scroll-axis")) != Some("horizontal")
        {
            for child in &node.children {
                if !is_layout_child(child) || not_rendered(child) {
                    continue;
                }
                let child_styles = index.for_node(child);
                if is_out_of_flow(&child_styles) {
                    continue;
                }
                if let Some(height) = child_styles
                    .definite_property("height")
                    .filter(|entry| is_percent_length(&entry.value))
                {
                    let mut item = self.warning(
                        height.span,
                        "W131_TAFFY_LAYOUT_TRAP",
                        "direct child of vertical `scroll_view` sets percentage `height`, which can collapse or trap scrolling in Taffy",
                        "remove percentage `height` (use intrinsic sizing or `min-height: 100%`) so scroll content can grow beyond the viewport",
                    );
                    item.related_spans.push(self.related(
                        node.span,
                        "This vertical `scroll_view` constrains percentage heights to its viewport",
                    ));
                    self.warn_once(item);
                }
            }
        }
        let horizontal_flex = match text(local.definite_property("flex-direction")) {
            Some("row" | "row-reverse") => true,
            Some("column" | "column-reverse") => false,
            _ => node.tag == "row",
        };
        if horizontal_flex {
            for child in &node.children {
                if !is_layout_child(child) || not_rendered(child) {
                    continue;
                }
                let child_styles = index.for_node(child);
                if is_out_of_flow(&child_styles) {
                    continue;
                }
                if text(child_styles.definite_property("text-overflow")) == Some("ellipsis")
                    && has_positive_flex_grow(&child_styles)
                    && child_styles.definite_property("width").is_none()
                    && child_styles.definite_property("min-width").is_none()
                    && !child_styles.could_style("min-width", |_| true)
                {
                    let mut item = self.warning(
                        child.span,
                        "W131_TAFFY_LAYOUT_TRAP",
                        "flexible item with `text-overflow: \"ellipsis\"` inside a horizontal flex container omits `min-width: 0px`",
                        "add `min-width: 0px` so Taffy can shrink the item below its intrinsic text width and render the ellipsis",
                    );
                    item.related_spans.push(self.related(
                        node.span,
                        "This horizontal flex container defaults flex items to `min-width: auto`",
                    ));
                    self.warn_once(item);
                }
            }
        }
    }

    /// W132: Style selector attribute equality predicates (`[attr=val]` / `[attr="val"]`) targeting
    /// a closed domain — either a `@style-facts` enum/union/bool or a standard closed-domain
    /// runtime `data-*` attribute (`data-side`, `data-align`, `data-edge`, `data-orientation`,
    /// `data-drop-zone`, boolean `data-*` flags) — must match a valid value (catching typos and
    /// wrong-case values that would otherwise compile silently and never match at runtime).
    pub(super) fn enum_selector_variants(&mut self, types: &TypeGraph) {
        for style in descendants(&self.blueprint.declarations).filter(|node| node.tag == "style") {
            let file_id = style.span.file_id;
            for entry in style.entries.iter().filter(|entry| {
                entry.name.is_none() || entry.name.as_deref() == Some("@predicates")
            }) {
                let Some(fragment) = entry.as_str() else {
                    continue;
                };
                let parse = fret_syntax::parse_selector(fragment);
                if !parse.is_ok() {
                    continue;
                }
                for attr_node in parse
                    .root()
                    .descendants()
                    .filter(|node| node.kind() == K::Attribute)
                {
                    let Some(attr_name) = key(&attr_node).map(|k| trimmed(&k).0.to_owned()) else {
                        continue;
                    };
                    let mut tail = attr_node
                        .children_with_tokens()
                        .filter(|item| !item.kind().is_trivia())
                        .skip_while(|item| item.kind() != K::Eq);
                    if tail.next().is_none() {
                        continue;
                    }
                    let raw = tail
                        .take_while(|item| item.kind() != K::RBracket)
                        .map(|item| item.text().to_owned())
                        .collect::<String>();
                    let expected = decode_string_literal(&raw).unwrap_or(raw);
                    let domain = types
                        .style_fact_type(file_id, &attr_name)
                        .and_then(|ty| closed_type_domain(types, ty, &attr_name))
                        .or_else(|| known_runtime_data_domain(&attr_name));
                    let Some((type_label, allowed, nullable)) = domain else {
                        continue;
                    };
                    if nullable && expected == "null" {
                        continue;
                    }
                    if allowed.is_empty() || allowed.iter().any(|v| v == &expected) {
                        continue;
                    }
                    let suggestion = allowed
                        .iter()
                        .find(|variant| variant.eq_ignore_ascii_case(&expected));
                    let valid_list = allowed.join(", ");
                    let fix = match suggestion {
                        Some(candidate) => format!(
                            "did you mean `[{attr_name}=\"{candidate}\"]`? Valid values: {valid_list}"
                        ),
                        None => format!("use one of the valid values: {valid_list}"),
                    };
                    let item = self.warning(
                        entry.span,
                        "W132_ENUM_SELECTOR_VARIANT",
                        format!(
                            "selector predicate `[{attr_name}={expected}]` does not match any valid value of `{type_label}`"
                        ),
                        &fix,
                    );
                    self.warn_once(item);
                }
            }
        }
    }
}

type ClosedDomain = (String, Vec<String>, bool);

fn known_runtime_data_domain(attr: &str) -> Option<ClosedDomain> {
    let values: &[&str] = match attr {
        "data-side" | "data-edge" => &["top", "bottom", "left", "right"],
        "data-align" => &["start", "center", "end"],
        "data-orientation" => &["horizontal", "vertical"],
        "data-drop-zone" => &["inside", "before", "after"],
        "data-instant" => &["group", "true", "false"],
        "data-active"
        | "data-disabled"
        | "data-open"
        | "data-selected"
        | "data-placeholder"
        | "data-editing"
        | "data-loading"
        | "data-readonly"
        | "data-invalid"
        | "data-required"
        | "data-empty"
        | "data-mixed"
        | "data-capturing"
        | "data-transfer-active"
        | "data-picked"
        | "data-drop-target"
        | "data-paused"
        | "data-dragging"
        | "data-pinned"
        | "data-indeterminate"
        | "data-filled"
        | "data-urgent"
        | "data-closable"
        | "data-dirty"
        | "data-today"
        | "data-in-range"
        | "data-outside"
        | "data-preview" => &["true", "false"],
        _ => return None,
    };
    Some((
        attr.to_owned(),
        values.iter().map(|v| (*v).to_owned()).collect(),
        false,
    ))
}

fn closed_type_domain(
    types: &TypeGraph,
    mut ty: fret_data::schema::TypeId,
    attr_name: &str,
) -> Option<ClosedDomain> {
    let mut nullable = false;
    loop {
        match types.get_type(ty) {
            Some(Type::Consensus(inner)) => ty = *inner,
            Some(Type::Nullable(inner)) => {
                nullable = true;
                ty = *inner;
            }
            _ => break,
        }
    }
    match types.get_type(ty) {
        Some(Type::Nominal(_)) => match types.nominal_type(ty) {
            Some((name, Members::Enum(cases))) => Some((
                name.to_owned(),
                cases.iter().map(|(case, _)| case.to_string()).collect(),
                nullable,
            )),
            _ => None,
        },
        Some(Type::Union(literals)) => Some((
            format!("@{attr_name}"),
            literals.iter().map(|lit| lit.to_string()).collect(),
            nullable,
        )),
        Some(Type::Scalar(_, ValueKind::Bool)) => Some((
            "Bool".to_owned(),
            vec!["true".to_owned(), "false".to_owned()],
            nullable,
        )),
        _ => None,
    }
}

fn is_layout_child(node: &BlueprintNode) -> bool {
    !matches!(
        node.tag.as_str(),
        "style" | "on" | "if" | "else-if" | "else" | "for" | "slot" | "state" | "param" | "let"
    )
}

fn is_out_of_flow(styles: &NodeStyles<'_, '_>) -> bool {
    matches!(
        text(styles.definite_property("position")),
        Some("absolute" | "fixed")
    )
}

fn is_percent_length(value: &PropExpr) -> bool {
    matches!(
        value,
        PropExpr::Literal(UiValue::Length(Length::Percent(_)))
    ) || matches!(value, PropExpr::Literal(UiValue::Str(text)) if text.trim().ends_with('%'))
}

fn is_full_percent_height(value: &PropExpr) -> bool {
    matches!(value, PropExpr::Literal(UiValue::Length(Length::Percent(p))) if (*p - 100.0).abs() < f32::EPSILON)
        || matches!(value, PropExpr::Literal(UiValue::Str(text)) if text.trim() == "100%")
}

fn has_positive_flex_grow(styles: &NodeStyles<'_, '_>) -> bool {
    let positive = |entry: Option<&BlueprintEntry>| match entry.map(|entry| &entry.value) {
        Some(PropExpr::Literal(UiValue::F64(n))) => *n > 0.0,
        Some(PropExpr::Literal(UiValue::I64(n))) => *n > 0,
        Some(PropExpr::Literal(UiValue::U64(n))) => *n > 0,
        Some(PropExpr::Literal(UiValue::Str(text))) => text
            .split_whitespace()
            .next()
            .and_then(|token| token.parse::<f64>().ok())
            .is_some_and(|n| n > 0.0),
        _ => false,
    };
    positive(styles.definite_property("flex-grow")) || positive(styles.definite_property("flex"))
}

pub(super) fn style_visible(style: &BlueprintNode, part: &BlueprintNode) -> bool {
    style.exported || style.span.file_id == part.span.file_id
}

pub(super) fn matches_prefix(prefix: &str, part: &BlueprintNode) -> bool {
    let id = text(part.prop("id"));
    let mut pieces = prefix.split_inclusive(['.', '#']).peekable();
    let mut marker = None;
    while let Some(piece) = pieces.next() {
        let value = piece.trim_end_matches(['.', '#']);
        let matches = match marker {
            Some(b'.') => has_class(part, value),
            Some(b'#') => id == Some(value),
            _ => value.is_empty() || value == "*" || value == part.tag,
        };
        if !matches {
            return false;
        }
        marker = piece.as_bytes().last().copied();
        if pieces.peek().is_none() && matches!(marker, Some(b'.' | b'#')) {
            return false;
        }
    }
    true
}

pub(super) fn positive_pseudo<'a>(
    selector: &'a str,
    name: &'a str,
) -> impl Iterator<Item = usize> + 'a {
    top_level_colons(selector).filter(move |&start| {
        selector[start + 1..]
            .strip_prefix(name)
            .is_some_and(|tail| {
                !tail.starts_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
            })
    })
}

pub(super) fn top_level_colons(selector: &str) -> impl Iterator<Item = usize> + '_ {
    let mut depth = 0;
    let mut quote = None;
    selector.char_indices().filter_map(move |(start, ch)| {
        if let Some(delimiter) = quote {
            if delimiter == ch {
                quote = None;
            }
        } else {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '[' | '(' => depth += 1,
                ']' | ')' => depth -= 1,
                ':' if depth == 0 => return Some(start),
                _ => {}
            }
        }
        None
    })
}

fn plain_primitive(node: &BlueprintNode) -> bool {
    matches!(
        node.tag.as_str(),
        "box" | "row" | "col" | "stack" | "grid" | "text" | "button" | "icon" | "image"
    )
}

pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
}

fn single_selector(style: &BlueprintNode) -> Option<&str> {
    (style.arg(1).is_none() && style.prop("@predicates").is_none())
        .then(|| text(style.arg(0)))
        .flatten()
}

fn static_selector(selector: &str) -> bool {
    !selector.is_empty()
        && selector
            .split(['.', '#'])
            .enumerate()
            .all(|(index, piece)| (index == 0 && matches!(piece, "" | "*")) || identifier(piece))
}

pub(super) fn style_prop<'a>(style: &'a BlueprintNode, name: &str) -> Option<&'a BlueprintEntry> {
    style.children.iter().rfind(|node| node.tag == name)?.arg(0)
}

pub(super) fn has_class(node: &BlueprintNode, class: &str) -> bool {
    text(node.prop("class")).is_some_and(|value| value.split_whitespace().any(|name| name == class))
}

fn could_have_class(node: &BlueprintNode, class: &str) -> bool {
    has_class(node, class)
        || node
            .prop("class")
            .is_some_and(|entry| !matches!(entry.value, PropExpr::Literal(_)))
        || node
            .prop(&format!("class:{class}"))
            .is_some_and(|entry| !literal_bool(Some(entry), false))
}

fn styles_share_scope(base: &BlueprintNode, focus: &BlueprintNode) -> bool {
    base.exported || base.span.file_id == focus.span.file_id
}

fn focus_prefix(selector: &str) -> Option<&str> {
    let (prefix, suffix) = selector.split_once(':')?;
    if !static_selector(prefix) || !prefix.contains(['.', '#']) {
        return None;
    }
    let tail = suffix
        .strip_prefix("focus-visible")
        .or_else(|| suffix.strip_prefix("focus-within"))?;
    (tail.is_empty() || tail == ":not(:disabled)").then_some(prefix)
}

fn inset_offset_axes(
    blueprint: &UiBlueprint,
    palettes: &Palettes,
    entry: &BlueprintEntry,
    depth: usize,
) -> (bool, bool) {
    match &entry.value {
        PropExpr::Literal(value) => {
            let mut style = NodeStyle::default();
            if style.apply_property("box-shadow", value)
                && let Some(shadow) = style
                    .decoration
                    .as_ref()
                    .and_then(|decoration| decoration.shadows.iter().find(|shadow| shadow.inset))
            {
                (shadow.offset[0] != 0.0, shadow.offset[1] != 0.0)
            } else {
                (false, false)
            }
        }
        PropExpr::Token(name) if depth < 16 => {
            let canonical = blueprint.canonical_token(entry.span.file_id, name);
            let local: Vec<_> = blueprint
                .declarations("tokens")
                .flat_map(|block| &block.children)
                .filter(|token| {
                    blueprint.canonical_token(token.span.file_id, &token.tag) == canonical
                        && (token.exported || token.span.file_id == entry.span.file_id)
                })
                .filter_map(|token| token.arg(0))
                .collect();
            if !local.is_empty() {
                let mut x = true;
                let mut y = true;
                for value in local {
                    let (vx, vy) = inset_offset_axes(blueprint, palettes, value, depth + 1);
                    x &= vx;
                    y &= vy;
                }
                return (x, y);
            }
            let Some(variants) = blueprint
                .dependencies
                .get(entry.span.file_id as usize)
                .and_then(|dep| palettes.get(palette_package(&dep.uri)?))
            else {
                return (false, false);
            };
            let mut x = false;
            let mut y = false;
            for palette in variants {
                if let Some(value) = palette
                    .declarations("tokens")
                    .flat_map(|block| &block.children)
                    .find(|token| token.tag == *name)
                    .and_then(|token| token.arg(0))
                {
                    let (vx, vy) = inset_offset_axes(palette, palettes, value, depth + 1);
                    x |= vx;
                    y |= vy;
                }
            }
            (x, y)
        }
        _ => (false, false),
    }
}
