use std::collections::HashMap;

use fret_core::{NodeStyle, layout::Length};
use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue, ValueKind,
    patch::CustomTagSpec,
    schema::{Members, Type, TypeGraph, VISUAL_PROJECTION_STATES},
};
use fret_syntax::{SyntaxKind as K, decode_string_literal};

use crate::{
    compiler_diagnostics::{Palettes, palette_for},
    semantic::index::{key, trimmed},
};

use super::{
    SkinLint,
    cascade::{Collision, NodeStyles, StyleIndex, unique_projection_target},
    descendants, literal_bool, text,
};

const SCROLL_PROPS: &[&str] = &["overscroll-behavior", "scroll-axis"];
const ACTIVE_TACTILE_PROPS: &[(&str, &str)] = &[
    ("background", "bg"),
    ("border-color", "border-color"),
    ("scale", "scale"),
    ("scale-x", "scale-x"),
    ("scale-y", "scale-y"),
    ("translate-x", "translate-x"),
    ("translate-y", "translate-y"),
];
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

    pub(super) fn state_conflict(&mut self, conflict: Collision<'_>) {
        let properties = conflict.properties.join("`, `");
        let mut item = self.warning(
            conflict.later.span,
            "W150_STATE_INDICATOR_OVERRIDE",
            format!(
                "this interactive rule masks the coexisting `{}` indicator (`{properties}`)",
                conflict.state
            ),
            "guard this selector against the protected state or give a combined-state rule higher cascade priority",
        );
        item.related_spans.push(self.related(
            conflict.earlier.span,
            "The coexisting indicator is declared here",
        ));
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

    /// W139: `text` and `rich_text` nodes do not inherit `color` from parent containers in Fret.
    /// When a container (`button`, `box`, `row`, `col`, `stack`, `grid`, `scroll_view`) authors
    /// `color` (inline or via a matching style) while a descendant `text` node inside the same
    /// template supplies no `color` of its own, the child renders as default `#000000` (invisible
    /// on dark themes).
    pub(super) fn parent_text_color_not_inherited(&mut self, index: &StyleIndex<'a>) {
        for template in self.blueprint.declarations("template") {
            self.walk_parent_text_color(&template.children, index, None);
        }
    }

    fn walk_parent_text_color(
        &mut self,
        nodes: &'a [BlueprintNode],
        index: &StyleIndex<'a>,
        color_parent: Option<&'a BlueprintNode>,
    ) {
        for node in nodes {
            if literal_bool(node.prop("when"), false) {
                continue;
            }
            match node.tag.as_str() {
                "style" | "on" | "state" | "computed" | "tokens" | "theme" => continue,
                "if" | "else-if" if literal_bool(node.arg(0), false) => continue,
                "if" | "else-if" | "else" | "for" | "match" | "match-arm" => {
                    self.walk_parent_text_color(&node.children, index, color_parent);
                    continue;
                }
                "slot" => {
                    self.walk_parent_text_color(&node.children, index, color_parent);
                    continue;
                }
                "text" | "rich_text" => {
                    if let Some(parent) = color_parent
                        && !is_static_empty_text(node)
                        && !forwards_dynamic_style(node)
                        && node.prop("color").is_none()
                        && !index.for_node(node).could_style("color", |_| true)
                    {
                        let mut item = self.warning(
                            node.span,
                            "W139_PARENT_TEXT_COLOR_NOT_INHERITED",
                            format!(
                                "`{}` has no `color` of its own; parent `{}` `color` is not inherited in Fret and falls back to default black",
                                node.tag, parent.tag
                            ),
                            "set `color` directly on this text node or apply a text class",
                        );
                        let parent_span =
                            parent.prop("color").map_or(parent.span, |entry| entry.span);
                        item.related_spans.push(self.related(
                            parent_span,
                            format!("Parent `{}` supplies `color` here, which does not inherit to child text", parent.tag),
                        ));
                        self.warn_once(item);
                    }
                    continue;
                }
                _ => {}
            }
            let next_parent = if is_color_container(node)
                && (node.prop("color").is_some() || index.for_node(node).definitely_styles("color"))
            {
                Some(node)
            } else {
                color_parent
            };
            self.walk_parent_text_color(&node.children, index, next_parent);
        }
    }

    /// W140: Referencing a static class name that matches zero visible style rules in scope while
    /// an imported module declares a non-exported (or package-private cross-package) style rule for
    /// that exact class silently drops all layout and visual styling.
    pub(super) fn unexported_imported_classes(&mut self, index: &StyleIndex<'a>) {
        let mut by_class: HashMap<&str, Vec<(&'a BlueprintNode, bool)>> = HashMap::new();
        for (rule_node, themed, class_name) in index.class_rules() {
            by_class
                .entry(class_name)
                .or_default()
                .push((rule_node, themed));
        }
        if by_class.is_empty() {
            return;
        }
        for template in self.blueprint.declarations("template") {
            for node in descendants(&template.children) {
                if matches!(
                    node.tag.as_str(),
                    "style"
                        | "on"
                        | "if"
                        | "else-if"
                        | "else"
                        | "for"
                        | "match"
                        | "match-arm"
                        | "slot"
                        | "@root"
                ) {
                    continue;
                }
                let node_styles = index.for_node(node);
                let mut authored: Vec<(&str, SourceSpan)> = Vec::new();
                if let Some(entry) = node.prop("class")
                    && let Some(raw) = text(Some(entry))
                {
                    for token in raw.split_whitespace() {
                        if identifier(token) {
                            authored.push((token, entry.span));
                        }
                    }
                }
                for entry in node.entries.iter() {
                    if let Some(class_name) = entry
                        .name
                        .as_deref()
                        .and_then(|name| name.strip_prefix("class:"))
                        && identifier(class_name)
                        && !literal_bool(Some(entry), false)
                    {
                        authored.push((class_name, entry.span));
                    }
                }
                for (class_name, span) in authored {
                    if node_styles.has_local_class_rule(class_name) {
                        continue;
                    }
                    let Some(rules) = by_class.get(class_name) else {
                        continue;
                    };
                    if rules.iter().any(|&(rule, themed)| {
                        rule_visible_to(self.blueprint, rule, themed, node.span.file_id)
                    }) {
                        continue;
                    }
                    let Some(&(hidden_rule, _)) = rules
                        .iter()
                        .find(|&&(rule, _)| rule.span.file_id != node.span.file_id)
                    else {
                        continue;
                    };
                    let same_pkg =
                        same_package(self.blueprint, node.span.file_id, hidden_rule.span.file_id);
                    let fix = if same_pkg {
                        format!(
                            "mark the imported rule with `export(package) style` (or `export style`) so this module can match `.{class_name}`"
                        )
                    } else {
                        format!(
                            "mark the imported rule with `export style` so external packages can match `.{class_name}`"
                        )
                    };
                    let mut item = self.warning(
                        span,
                        "W140_UNEXPORTED_IMPORTED_CLASS",
                        format!(
                            "class `.{class_name}` matches no visible style here, but an imported module defines a non-exported style for `.{class_name}`"
                        ),
                        &fix,
                    );
                    item.related_spans.push(self.related(
                        hidden_rule.span,
                        format!("Non-exported style targeting `.{class_name}` is declared here"),
                    ));
                    self.warn_once(item);
                }
            }
        }
    }

    /// W141: An interactive `:active` style rule that changes tactile paint or transform
    /// properties (`bg`, `border-color`, `scale*`, `translate*`) while still inheriting a non-zero
    /// `@transition` produces sluggish press feedback instead of responding on frame 0.
    pub(super) fn sluggish_active_transitions(&mut self, index: &StyleIndex<'a>) {
        for template in self.blueprint.declarations("template") {
            for node in descendants(&template.children) {
                if matches!(
                    node.tag.as_str(),
                    "style"
                        | "on"
                        | "if"
                        | "else-if"
                        | "else"
                        | "for"
                        | "match"
                        | "match-arm"
                        | "slot"
                        | "@root"
                        | "state"
                        | "computed"
                        | "tokens"
                        | "theme"
                ) {
                    continue;
                }
                let styles = index.for_node(node);
                for (rule, selector) in styles.matching_rules() {
                    if !selector.targets_node(node) {
                        continue;
                    }
                    for pose in selector.active_poses() {
                        if !pose.could_match_on(node) {
                            continue;
                        }
                        let sluggish: Vec<&str> = ACTIVE_TACTILE_PROPS
                            .iter()
                            .filter_map(|&(canonical, display)| {
                                (rule.property(canonical).is_some()
                                    && !styles.has_fixed_property(canonical)
                                    && styles.has_transition_in_pose(canonical, &pose))
                                .then_some(display)
                            })
                            .collect();
                        if !sluggish.is_empty() {
                            let props = sluggish.join("`, `");
                            let resets = sluggish
                                .iter()
                                .map(|prop| format!("@transition({prop}, 0ms, \"linear\")"))
                                .collect::<Vec<_>>()
                                .join("; ");
                            let item = self.warning(
                                rule.node.span,
                                "W141_SLUGGISH_ACTIVE_TRANSITION",
                                format!(
                                    "`:active` updates `{props}` while inheriting a non-zero `@transition`; press feedback will lag instead of responding immediately"
                                ),
                                &format!("reset press timing on `:active` with `{resets}`"),
                            );
                            self.warn_once(item);
                        }
                    }
                }
            }
        }
    }

    /// W143: A fixed pixel `line-height` paired with a scalable `rem` `font-size` causes
    /// overlapping lines under WCAG 2x text scaling (`--text-scale 2`).
    pub(super) fn fixed_line_height_with_scalable_font(
        &mut self,
        index: &StyleIndex<'a>,
        palettes: &Palettes,
    ) {
        let emit = |this: &mut Self, lh: &BlueprintEntry, font: &BlueprintEntry| {
            let mut item = this.warning(
                lh.span,
                "W143_FIXED_LINE_HEIGHT_WITH_SCALABLE_FONT",
                "fixed pixel `line-height` with a scalable `rem` `font-size` causes overlapping lines at 2x text scale",
                "use a relative multiplier such as `\"1.4x\"` or `\"normal\"` so line height scales with text",
            );
            item.related_spans.push(this.related(
                font.span,
                "This scalable `rem` `font-size` grows with root text scale",
            ));
            this.warn_once(item);
        };
        for style in descendants(&self.blueprint.declarations).filter(|node| node.tag == "style") {
            if let Some(lh) = style_prop(style, "line-height").filter(|e| is_fixed_px_length(e))
                && let Some(font) = style_prop(style, "font-size")
                    .filter(|e| entry_is_rem_length(self.blueprint, palettes, e, 0))
            {
                emit(self, lh, font);
            }
        }
        for template in self.blueprint.declarations("template") {
            for node in descendants(&template.children) {
                if matches!(
                    node.tag.as_str(),
                    "style"
                        | "on"
                        | "if"
                        | "else-if"
                        | "else"
                        | "for"
                        | "match"
                        | "match-arm"
                        | "slot"
                        | "@root"
                        | "state"
                        | "computed"
                        | "tokens"
                        | "theme"
                ) {
                    continue;
                }
                let styles = index.for_node(node);
                if let Some(lh) = styles
                    .definite_property("line-height")
                    .filter(|e| is_fixed_px_length(e))
                    && let Some(font) = styles
                        .definite_property("font-size")
                        .filter(|e| entry_is_rem_length(self.blueprint, palettes, e, 0))
                {
                    emit(self, lh, font);
                }
            }
        }
    }

    /// W145: `selectable` is a direct `text` node property, not a `NodeStyle` property.
    /// Authoring `selectable: true` or `selectable: false` inside a `style (...)` rule is silently
    /// ignored at runtime and leaves diagnostic/error text unselectable.
    pub(super) fn selectable_in_style_rule(&mut self) {
        for style in descendants(&self.blueprint.declarations).filter(|node| node.tag == "style") {
            for child in &style.children {
                if child.tag != "selectable" {
                    continue;
                }
                let is_true = literal_bool(child.arg(0), true);
                let (message, fix) = if is_true {
                    (
                        "`selectable: true` inside a `style` rule has no effect; text selection is a direct `text` node property, not a style property",
                        "move `selectable: true` directly onto the target `text` node",
                    )
                } else {
                    (
                        "`selectable` inside a `style` rule is ignored because text selection is a direct `text` node property, not a style property",
                        "remove `selectable` from this `style` rule (`text` nodes default to non-selectable)",
                    )
                };
                self.warn_once(self.warning(
                    child.span,
                    "W145_SELECTABLE_IN_STYLE_RULE",
                    message,
                    fix,
                ));
            }
        }
    }

    /// W146: Structural and text-editor configuration properties (`multiline`, `max-length`,
    /// `ime-purpose`, `key`, `item-key`, `test-id`, `part`, `when`, `auto-focus`, etc.) are direct
    /// node properties, not style properties; authoring them inside `style (...)` is silently ignored.
    pub(super) fn node_only_prop_in_style_rule(&mut self) {
        const NODE_ONLY_STYLE_PROPS: &[&str] = &[
            "multiline",
            "primary-enter-submit",
            "clear-on-escape",
            "select-all-on-focus",
            "deselect-on-focus-loss",
            "middle-mouse-paste",
            "max-length",
            "caret-blink-ms",
            "ime-purpose",
            "input-mode",
            "enter-key-hint",
            "key",
            "item-key",
            "test-id",
            "part",
            "when",
            "auto-focus",
        ];
        for style in descendants(&self.blueprint.declarations).filter(|node| node.tag == "style") {
            for child in &style.children {
                if !NODE_ONLY_STYLE_PROPS.contains(&child.tag.as_str()) {
                    continue;
                }
                let prop = &child.tag;
                self.warn_once(self.warning(
                    child.span,
                    "W146_NODE_ONLY_PROP_IN_STYLE_RULE",
                    format!(
                        "`{prop}` inside a `style` rule is ignored because it is a direct node property, not a style property"
                    ),
                    &format!("move `{prop}` directly onto the target node instead of authoring it inside `style`"),
                ));
            }
        }
    }

    /// W147: Passing a literal 0..1 fractional float (e.g. `0.55`) to a 0..100 progress bar or
    /// meter renders nearly empty (`1%`) instead of the intended percentage (`55%`).
    pub(super) fn progress_fractional_value(&mut self) {
        let literal_fraction = |entry: Option<&BlueprintEntry>| -> Option<(SourceSpan, f64)> {
            let entry = entry?;
            match entry.value {
                PropExpr::Literal(UiValue::F64(value))
                    if value.is_finite() && value > 0.0 && value < 1.0 =>
                {
                    Some((entry.span, value))
                }
                _ => None,
            }
        };
        let literal_max_is_unit_or_dynamic = |entry: Option<&BlueprintEntry>| -> bool {
            match entry.map(|entry| &entry.value) {
                None => false,
                Some(PropExpr::Literal(UiValue::I64(value))) => *value <= 1,
                Some(PropExpr::Literal(UiValue::U64(value))) => *value <= 1,
                Some(PropExpr::Literal(UiValue::F64(value))) => *value <= 1.0,
                Some(_) => true,
            }
        };
        for template in self.blueprint.declarations("template") {
            for node in descendants(&template.children) {
                if node.tag == "use"
                    && let Some(callee) = text(node.arg(0))
                    && matches!(callee.rsplit("::").next(), Some("ProgressBar" | "Progress"))
                    && !literal_max_is_unit_or_dynamic(node.prop("max"))
                    && let Some((span, value)) = literal_fraction(node.prop("value"))
                {
                    let pct = value * 100.0;
                    self.warn_once(self.warning(
                        span,
                        "W147_PROGRESS_FRACTIONAL_VALUE",
                        format!(
                            "`{callee}(value: {value})` passes a 0..1 fraction to a 0..100 progress bar (renders as {value:.2}% instead of {pct:.0}%)"
                        ),
                        &format!(
                            "pass a 0..100 percentage such as `{pct:.0}` (or multiply a 0..1 fraction by 100)"
                        ),
                    ));
                } else if text(node.prop("role")) == Some("progressbar")
                    && !literal_max_is_unit_or_dynamic(node.prop("aria-valuemax"))
                    && let Some((span, value)) = literal_fraction(node.prop("aria-valuenow"))
                {
                    let pct = value * 100.0;
                    self.warn_once(self.warning(
                        span,
                        "W147_PROGRESS_FRACTIONAL_VALUE",
                        format!(
                            "`aria-valuenow: {value}` passes a 0..1 fraction to a 0..100 progressbar"
                        ),
                        &format!(
                            "pass a 0..100 percentage such as `{pct:.0}`, or set `aria-valuemax: 1`"
                        ),
                    ));
                } else if node.tag == "meter"
                    && !literal_max_is_unit_or_dynamic(node.prop("max"))
                    && let Some((span, value)) = literal_fraction(node.prop("value"))
                {
                    let pct = value * 100.0;
                    self.warn_once(self.warning(
                        span,
                        "W147_PROGRESS_FRACTIONAL_VALUE",
                        format!(
                            "`meter` `value: {value}` passes a 0..1 fraction to a 0..100 meter"
                        ),
                        &format!("pass a 0..100 value such as `{pct:.0}`, or set `max: 1`"),
                    ));
                }
            }
        }
    }

    /// W136 checks equality predicates against typed facts and closed runtime domains.
    pub(super) fn enum_selector_variants(
        &mut self,
        types: &TypeGraph,
        index: &StyleIndex<'a>,
        tags: &[CustomTagSpec],
    ) {
        let mut scopes = SelectorScopes::default();
        scopes.collect(&self.blueprint.declarations, tags, None, None);
        for style in descendants(&self.blueprint.declarations).filter(|node| node.tag == "style") {
            let file_id = style.span.file_id;
            let owner = scopes.local_styles.get(&style.span).copied();
            let mut target = None;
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
                let fragment_start = self.selector_fragment_start(entry, fragment);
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
                    let domain = if let Some(ty) = types.style_fact_type(file_id, &attr_name) {
                        closed_type_domain(types, ty, &attr_name)
                    } else {
                        if !attr_name.starts_with("data-") {
                            continue;
                        }
                        let node = *target
                            .get_or_insert_with(|| unique_projection_target(style, owner, index));
                        if node.is_some_and(|node| node.prop(&attr_name).is_some()) {
                            continue;
                        }
                        node.filter(|node| !visual_from_projects(node, &attr_name))
                            .and_then(|node| scopes.projected_domain(node, &attr_name))
                            .or_else(|| known_runtime_data_domain(&attr_name))
                    };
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
                    let (_, range) = trimmed(&attr_node);
                    let item = self.warning(
                        SourceSpan {
                            start: fragment_start + range.start as usize,
                            len: range.len() as usize,
                            ..entry.span
                        },
                        "W136_RUNTIME_DATA_SELECTOR_VARIANT",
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

    fn selector_fragment_start(&self, entry: &BlueprintEntry, fragment: &str) -> usize {
        let span = entry.span;
        self.blueprint
            .source_snapshot(span.file_id)
            .and_then(|source| source.bytes().get(span.start..span.start + span.len))
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .filter(|source| source.trim() == fragment)
            .map_or(span.start, |source| {
                span.start + source.len() - source.trim_start().len()
            })
    }
}

type ClosedDomain = (String, Vec<String>, bool);

#[derive(Default)]
struct SelectorScopes<'a, 'tags> {
    controllers: HashMap<SourceSpan, (&'tags CustomTagSpec, Option<&'a str>)>,
    local_styles: HashMap<SourceSpan, &'a BlueprintNode>,
}

impl<'a, 'tags> SelectorScopes<'a, 'tags> {
    fn collect(
        &mut self,
        nodes: &'a [BlueprintNode],
        tags: &'tags [CustomTagSpec],
        parent: Option<&'a BlueprintNode>,
        controller: Option<&'tags CustomTagSpec>,
    ) {
        for node in nodes {
            if node.tag == "style" {
                if let Some(owner) = parent.filter(|owner| owner.tag != "theme") {
                    self.local_styles.insert(node.span, owner);
                }
                continue;
            }
            let own = tags
                .iter()
                .find(|tag| tag.tag == node.tag && tag.is_part_boundary());
            let projected = own.map(|tag| (tag, None)).or_else(|| {
                controller
                    .zip(text(node.prop("part")))
                    .map(|(tag, part)| (tag, Some(part)))
            });
            if node.tag != "use"
                && let Some(projected) = projected
            {
                self.controllers.insert(node.span, projected);
            }
            let controller = if node.tag == "use" {
                None
            } else {
                own.or(controller)
            };
            self.collect(&node.children, tags, Some(node), controller);
        }
    }

    fn projected_domain(&self, node: &BlueprintNode, attr: &str) -> Option<ClosedDomain> {
        if forwards_dynamic_style(node) || forwards_props(node) {
            return None;
        }
        let (controller, part) = self.controllers.get(&node.span)?;
        if !controller.projections().iter().any(|projection| {
            projection.part.map(|part| part.0) == *part && projection.state_attrs.contains(&attr)
        }) {
            return None;
        }
        // These domains come from the controller's Projection and StateProjector.
        let values: &[&str] = match (controller.tag, attr) {
            ("switch", "data-state") => &["off", "on"],
            ("drag_number", "data-state") => &["idle", "editing", "scrubbing"],
            ("hold_button", "data-state") => &["idle", "holding", "ready", "complete"],
            ("typewriter", "data-state") => &["revealing", "complete"],
            ("input_capture", "data-state") => &["idle", "capturing"],
            ("slot_transfer", "data-state") => &["idle", "active"],
            ("drag_number", "data-scrubbing") => &["true"],
            (_, "data-member-edge") => &["only", "first", "middle", "last"],
            _ => return None,
        };
        Some(runtime_domain(attr, values))
    }
}

fn visual_channel(attr: &str) -> Option<&str> {
    let channel = attr.strip_prefix("data-visual-")?;
    VISUAL_PROJECTION_STATES
        .iter()
        .any(|(name, _)| *name == channel)
        .then_some(channel)
}

fn visual_from_projects(node: &BlueprintNode, attr: &str) -> bool {
    visual_channel(attr).is_some_and(|channel| {
        text(node.prop("visual-from")).is_some_and(|link| {
            link.split_ascii_whitespace()
                .skip(1)
                .any(|name| name == channel)
        })
    })
}

fn runtime_domain(attr: &str, values: &[&str]) -> ClosedDomain {
    (
        attr.to_owned(),
        values.iter().map(|value| (*value).to_owned()).collect(),
        false,
    )
}

fn known_runtime_data_domain(attr: &str) -> Option<ClosedDomain> {
    let values: &[&str] = match attr {
        "data-side" | "data-edge" => &["top", "bottom", "left", "right"],
        "data-align" => &["start", "center", "end"],
        "data-orientation" => &["horizontal", "vertical"],
        "data-drop-zone" => &["inside", "before", "after"],
        "data-instant" => &["group", "true", "false"],
        "data-autoplay" => &["running", "paused"],
        "data-tree-focused" | "data-preview-rejected" | "data-drop-rejected" => &["true"],
        _ if visual_channel(attr).is_some() => &["true"],
        "data-state" => return None,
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
    Some(runtime_domain(attr, values))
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

fn is_color_container(node: &BlueprintNode) -> bool {
    matches!(
        node.tag.as_str(),
        "box" | "row" | "col" | "stack" | "grid" | "button" | "scroll_view"
    )
}

fn is_static_empty_text(node: &BlueprintNode) -> bool {
    let content = node
        .prop("text")
        .or_else(|| node.prop("value"))
        .or_else(|| node.arg(0));
    match content.map(|entry| &entry.value) {
        Some(PropExpr::Literal(UiValue::Str(s))) => s.is_empty(),
        None => true,
        _ => false,
    }
}

pub(super) fn forwards_dynamic_style(node: &BlueprintNode) -> bool {
    node.entries.iter().any(|entry| {
        (entry.name.is_none() && entry.as_str() == Some("...rest"))
            || entry
                .name
                .as_deref()
                .is_some_and(|name| name.starts_with("@export-part:"))
    }) || node
        .prop("class")
        .is_some_and(|entry| !matches!(entry.value, PropExpr::Literal(_)))
}

pub(super) fn forwards_props(node: &BlueprintNode) -> bool {
    node.entries.iter().any(|entry| {
        entry
            .name
            .as_deref()
            .is_some_and(|name| name.starts_with("@forward:"))
    })
}

fn uri_package_scope(uri: &str) -> &str {
    if uri.starts_with('@') {
        let mut parts = uri.splitn(3, '/');
        if let (Some(scope), Some(pkg)) = (parts.next(), parts.next()) {
            let len = scope.len() + 1 + pkg.len();
            return &uri[..len.min(uri.len())];
        }
    }
    if let Some((scheme, rest)) = uri.split_once("://") {
        let root = rest.split('/').next().unwrap_or(rest);
        return &uri[..scheme.len() + 3 + root.len()];
    }
    ""
}

fn same_package(blueprint: &UiBlueprint, importer: u32, definition: u32) -> bool {
    match (
        blueprint.dependencies.get(importer as usize),
        blueprint.dependencies.get(definition as usize),
    ) {
        (Some(importer), Some(definition)) => {
            uri_package_scope(importer.uri.as_str()) == uri_package_scope(definition.uri.as_str())
        }
        _ => importer == definition,
    }
}

fn rule_visible_to(
    blueprint: &UiBlueprint,
    rule: &BlueprintNode,
    themed: bool,
    target_file_id: u32,
) -> bool {
    if themed || rule.span.file_id == target_file_id {
        return true;
    }
    if !rule.exported {
        false
    } else if literal_bool(rule.prop("@export-package"), true) {
        same_package(blueprint, target_file_id, rule.span.file_id)
    } else {
        true
    }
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

fn is_fixed_px_length(entry: &BlueprintEntry) -> bool {
    matches!(
        entry.value,
        PropExpr::Literal(UiValue::Length(Length::Px(px))) if px.is_finite() && px > 0.0
    )
}

fn entry_is_rem_length(
    blueprint: &UiBlueprint,
    palettes: &Palettes,
    entry: &BlueprintEntry,
    depth: usize,
) -> bool {
    match &entry.value {
        PropExpr::Literal(UiValue::Length(Length::Rem(rem))) => rem.is_finite() && *rem > 0.0,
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
                return local
                    .into_iter()
                    .any(|value| entry_is_rem_length(blueprint, palettes, value, depth + 1));
            }
            let Some(variants) = blueprint
                .dependencies
                .get(entry.span.file_id as usize)
                .and_then(|dep| palette_for(&dep.uri, |scope| palettes.get(scope)))
            else {
                return false;
            };
            variants.iter().any(|palette| {
                palette
                    .declarations("tokens")
                    .flat_map(|block| &block.children)
                    .find(|token| token.tag == *name)
                    .and_then(|token| token.arg(0))
                    .is_some_and(|value| entry_is_rem_length(palette, palettes, value, depth + 1))
            })
        }
        _ => false,
    }
}
