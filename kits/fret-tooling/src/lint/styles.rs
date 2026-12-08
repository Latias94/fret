use fret_core::NodeStyle;
use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint};

use crate::compiler_diagnostics::{Palettes, palette_for};

use super::{
    SkinLint,
    cascade::{Collision, NodeStyles},
    descendants, literal_bool, text,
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
                .and_then(|dep| palette_for(&dep.uri, |scope| palettes.get(scope)))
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
