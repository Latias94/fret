//! Source lints for `@fret(1)` layout, presentation cost, and accessibility.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use fret_syntax::ast::{self, AstNode, Expr};
use fret_syntax::{BuiltinDirective, SyntaxKind as K, SyntaxNode};

use crate::{CompilerDiagnostic, PackageManifest, linker::LinkedProgram};

use super::super::nodes::{Controller, RootController, controller_stale_config_alias};
use super::{
    CAP_LAYOUT, CAP_TYPOGRAPHY, Source, actual, actual_value, branches, directives, dot,
    has_directive, key, literal, measure, milliseconds, name, named_argument, property_caps,
    ungroup,
};

struct Lints<'a, 'd> {
    source: Source<'a>,
    manifest: &'a PackageManifest,
    path: &'a str,
    repeated: Vec<(u32, u32)>,
    diagnostics: &'d mut Vec<CompilerDiagnostic>,
}

impl Lints<'_, '_> {
    fn emit(&mut self, rule: &str, node: &SyntaxNode, message: &'static str) {
        let range = node.range();
        self.diagnostics.extend(CompilerDiagnostic::from_lint(
            &self.manifest.lints,
            rule,
            self.path,
            Some((range.start, range.end)),
            message,
        ));
    }

    fn in_repeated_scope(&self, node: &SyntaxNode) -> bool {
        let range = node.range();
        let at = self
            .repeated
            .partition_point(|(start, _)| *start <= range.start);
        at.checked_sub(1)
            .and_then(|index| self.repeated.get(index))
            .is_some_and(|(_, end)| range.end <= *end)
    }
}

fn merged_ranges(mut spans: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    spans.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (start, end) in spans {
        if let Some((_, previous_end)) = merged.last_mut()
            && start <= *previous_end
        {
            *previous_end = (*previous_end).max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

fn rtl_locale(locale: &str) -> bool {
    let mut parts = locale.split('-');
    let language = parts.next().unwrap_or_default().to_ascii_lowercase();
    if let Some(script) = parts
        .take_while(|part| part.len() > 1)
        .find(|part| part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        return matches!(
            script.to_ascii_lowercase().as_str(),
            "arab" | "hebr" | "thaa" | "syrc" | "nkoo" | "adlm" | "rohg" | "mand" | "samr"
        );
    }
    matches!(
        language.as_str(),
        "ar" | "arc"
            | "ckb"
            | "dv"
            | "fa"
            | "he"
            | "iw"
            | "ks"
            | "nqo"
            | "ps"
            | "sd"
            | "syr"
            | "ug"
            | "ur"
            | "yi"
    )
}

fn rtl_package(manifest: &PackageManifest) -> bool {
    manifest.i18n.as_ref().is_some_and(|i18n| {
        i18n.locales.iter().any(|locale| rtl_locale(locale))
            || i18n
                .canonical
                .rsplit('/')
                .next()
                .and_then(|file| file.strip_suffix(".ftl"))
                .is_some_and(rtl_locale)
    })
}

fn physical_edge(property: &str, value: &Expr) -> bool {
    if property == "anchor" {
        return dot(value)
            .is_some_and(|name| name.split('_').any(|part| matches!(part, "left" | "right")));
    }
    if ["pad_", "padding_", "margin_", "border_", "radius_"]
        .iter()
        .any(|prefix| property.starts_with(prefix))
        && property
            .split('_')
            .any(|part| matches!(part, "left" | "right"))
    {
        return true;
    }
    matches!(
        property,
        "pad" | "padding" | "margin" | "border" | "radius" | "bg_image"
    ) && value
        .syntax()
        .descendants()
        .filter_map(ast::RecordField::cast)
        .any(|field| matches!(key(field.key()).as_deref(), Some("left" | "right")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    Inline,
    Block,
}

impl Axis {
    const BOTH: [Self; 2] = [Self::Inline, Self::Block];

    fn key(self) -> &'static str {
        match self {
            Self::Inline => "w",
            Self::Block => "h",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sizing {
    Auto,
    Fit,
    Stretch,
    Fixed,
    Relative,
    Unknown,
}

#[derive(Clone, Copy)]
struct Size {
    kind: Sizing,
    min: Option<(f64, &'static str)>,
    max: Option<(f64, &'static str)>,
}

impl Size {
    fn plain(kind: Sizing) -> Self {
        Self {
            kind,
            min: None,
            max: None,
        }
    }

    fn empty_stretch(self) -> bool {
        self.kind == Sizing::Stretch && self.min.is_none_or(|(min, _)| min <= 0.0)
    }

    fn short_touch_target(self) -> bool {
        self.max.is_some_and(|(max, unit)| {
            unit == "dp"
                && max < 44.0
                && self
                    .min
                    .is_none_or(|(min, unit)| (unit == "dp" || min == 0.0) && min < 44.0)
        })
    }
}

fn classify(source: Source<'_>, expression: Expr) -> Size {
    let Some(expression) = ungroup(expression) else {
        return Size::plain(Sizing::Unknown);
    };
    if let Some(member) = dot(&expression) {
        return Size::plain(match member.as_str() {
            "auto" => Sizing::Auto,
            "fit" => Sizing::Fit,
            "fill" => Sizing::Stretch,
            "split_lead" => Sizing::Fixed,
            _ => Sizing::Unknown,
        });
    }
    if let Expr::Call(call) = &expression
        && call.name().map(name).as_deref() == Some("clamp")
    {
        let mut args = call.arguments().filter_map(|arg| arg.value());
        let Some(minimum) = args.next() else {
            return Size::plain(Sizing::Unknown);
        };
        let Some(preferred) = args.next() else {
            return Size::plain(Sizing::Unknown);
        };
        let Some(maximum) = args.next() else {
            return Size::plain(Sizing::Unknown);
        };
        // A nested clamp still uses the classification of its preferred term.
        return Size {
            kind: classify(source, preferred).kind,
            min: measure(source, &minimum),
            max: measure(source, &maximum),
        };
    }
    if let Some((value, unit)) = measure(source, &expression) {
        return match unit {
            "fr" => Size::plain(Sizing::Stretch),
            "%" => Size::plain(Sizing::Relative),
            "dp" | "px" | "rem" | "vw" | "vh" | "vmin" | "vmax" => Size {
                kind: Sizing::Fixed,
                min: None,
                max: Some((value, unit)),
            },
            "" if value == 0.0 => Size {
                kind: Sizing::Fixed,
                min: None,
                max: Some((0.0, "dp")),
            },
            _ => Size::plain(Sizing::Unknown),
        };
    }
    Size::plain(Sizing::Unknown)
}

fn skin_axis_size(source: Source<'_>, node: &ast::Node, axis: Axis) -> Option<Size> {
    let skin_expr = actual(node, "skin")?;
    let expr = ungroup(skin_expr)?;
    let skin_name = match &expr {
        Expr::Name(n) => name(n.name()?),
        Expr::Call(call) => name(call.name()?),
        _ => return None,
    };
    let (_, definition) = source.resolve(&skin_name)?;
    if definition.kind() != K::Skin {
        return None;
    }
    let mut resolved = None;
    for child in definition.children() {
        if child.kind() == K::Body || child.kind() == K::SkinBody {
            for item in child.children() {
                if let Some(prop) = ast::Property::cast(item)
                    && let (Some(prop_key), Some(prop_val)) = (prop.key(), prop.value())
                {
                    let prop_name = key(Some(prop_key));
                    if prop_name.as_deref() == Some(axis.key())
                        || prop_name.as_deref() == Some("size")
                    {
                        resolved = Some(classify(source, prop_val));
                    }
                }
            }
        }
    }
    resolved
}

fn spacer_size(source: Source<'_>, node: &ast::Node) -> Size {
    let len = actual(node, "len").or_else(|| {
        node.actuals()
            .iter()
            .flat_map(ast::Actuals::arguments)
            .find(|arg| arg.key().is_none())
            .and_then(|arg| actual_value(&arg))
    });
    match len {
        Some(value) => classify(source, value),
        None => Size::plain(Sizing::Stretch),
    }
}

fn node_size(source: Source<'_>, node: &ast::Node, axis: Axis, parent_main: Option<Axis>) -> Size {
    if node.name().map(name).as_deref() == Some("spacer") && parent_main == Some(axis) {
        return spacer_size(source, node);
    }
    if let Some(value) = actual(node, axis.key()).or_else(|| actual(node, "size")) {
        classify(source, value)
    } else if actual(node, "anchor").as_ref().and_then(dot).as_deref() == Some("fill") {
        Size::plain(Sizing::Stretch)
    } else if let Some(skin_size) = skin_axis_size(source, node, axis) {
        skin_size
    } else {
        Size::plain(Sizing::Auto)
    }
}

fn main_axis(node: &ast::Node) -> Option<Axis> {
    match node.name().map(name)?.as_str() {
        "row" => Some(Axis::Inline),
        "col" => Some(Axis::Block),
        "scroll_view" => match actual(node, "axis").as_ref().and_then(dot).as_deref() {
            Some("both") => None,
            Some("x") => Some(Axis::Inline),
            _ => Some(Axis::Block),
        },
        "flow" => match actual(node, "dir").as_ref().and_then(dot).as_deref() {
            Some("col") => Some(Axis::Block),
            Some("row") => Some(Axis::Inline),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Parent<'a> {
    node: &'a ast::Node,
    definite: [bool; 2],
    sizing: [Size; 2],
    cross_stretch: [bool; 2],
    has_spread: bool,
    has_grandparent: bool,
}

impl Parent<'_> {
    fn definite(self, axis: Axis) -> bool {
        self.definite[axis as usize]
            && !(main_axis(self.node).is_some_and(|main| main != axis)
                && is_true(actual(self.node, "wrap")))
    }

    fn cross_stretches(self, axis: Axis) -> bool {
        self.cross_stretch[axis as usize]
    }
}

fn is_true(expression: Option<Expr>) -> bool {
    expression
        .as_ref()
        .and_then(literal)
        .is_some_and(|value| value.text() == "true")
}

fn is_false(expression: Option<Expr>) -> bool {
    expression
        .as_ref()
        .and_then(literal)
        .is_some_and(|value| value.text() == "false")
}

fn is_a11y_relation_prop(name: &str) -> bool {
    matches!(
        name,
        "labelled_by"
            | "described_by"
            | "aria_labelled_by"
            | "aria_described_by"
            | "aria_labelledby"
            | "aria_describedby"
            | "aria_errormessage"
    )
}

fn expr_produces_string_literal(expression: &Expr) -> bool {
    let Some(expression) = ungroup(expression.clone()) else {
        return false;
    };
    match expression {
        Expr::Literal(lit) => lit
            .value()
            .is_some_and(|token| matches!(token.kind(), K::String | K::Raw)),
        Expr::Format(_) => true,
        Expr::Ternary(ternary) => ternary
            .operands()
            .skip(1)
            .any(|branch| expr_produces_string_literal(&branch)),
        Expr::Match(matched) => matched
            .arms()
            .filter_map(|arm| arm.value())
            .any(|branch| expr_produces_string_literal(&branch)),
        _ => false,
    }
}

fn container_cross_stretch(node: &ast::Node) -> [bool; 2] {
    let tag = node.name().map(name).unwrap_or_default();
    let stretch_prop = is_true(actual(node, "cross_stretch"))
        || actual(node, "align").as_ref().and_then(dot).as_deref() == Some("stretch");
    let align_x_stretch =
        actual(node, "align_x").as_ref().and_then(dot).as_deref() == Some("stretch");
    let align_y_stretch =
        actual(node, "align_y").as_ref().and_then(dot).as_deref() == Some("stretch");
    match tag.as_str() {
        "row" => [false, stretch_prop || align_y_stretch],
        "col" | "scroll_view" | "scroll" => [stretch_prop || align_x_stretch, false],
        "flow" => match main_axis(node) {
            Some(Axis::Block) => [stretch_prop || align_x_stretch, false],
            _ => [false, stretch_prop || align_y_stretch],
        },
        "grid" => [align_x_stretch, align_y_stretch],
        _ => [false, false],
    }
}

fn has_overlay_dismiss_event(syntax: &SyntaxNode) -> bool {
    syntax.children().filter_map(ast::On::cast).any(|on| {
        on.event()
            .and_then(|event| event.identifier())
            .is_some_and(|id| matches!(id.text(), "dismiss" | "open_change" | "close"))
    })
}

fn subtree_has_close_route(syntax: &SyntaxNode) -> bool {
    for desc in syntax.descendants() {
        if let Some(part) = ast::PartSpec::cast(desc.clone())
            && key(part.name()).as_deref() == Some("close")
        {
            return true;
        }
        if let Some(on) = ast::On::cast(desc)
            && on
                .event()
                .and_then(|event| event.identifier())
                .is_some_and(|id| {
                    matches!(
                        id.text(),
                        "dismiss" | "open_change" | "close" | "press" | "activate" | "click"
                    )
                })
        {
            return true;
        }
    }
    false
}

fn count_exclusive_parts(syntax: &SyntaxNode, target: &str) -> (usize, Option<SyntaxNode>) {
    match syntax.kind() {
        K::IfNode | K::MatchNode => branches(syntax)
            .map(|branch| branch.map_or((0, None), |body| count_exclusive_parts(&body, target)))
            .max_by_key(|(count, _)| *count)
            .unwrap_or((0, None)),
        K::Node => {
            let Some(node) = ast::Node::cast(syntax.clone()) else {
                return (0, None);
            };
            let mut total = 0usize;
            let mut duplicate = None;
            for part in node.parts() {
                if key(part.name()).as_deref() == Some(target) {
                    total += 1;
                    if total == 2 && duplicate.is_none() {
                        duplicate = Some(part.syntax().clone());
                    }
                }
            }
            if let Some(body) = node.body() {
                let (child_count, child_dup) = count_exclusive_parts(body.syntax(), target);
                if total == 1 && child_count >= 1 && duplicate.is_none() {
                    duplicate = child_dup.or_else(|| Some(body.syntax().clone()));
                } else if duplicate.is_none() {
                    duplicate = child_dup;
                }
                total += child_count;
            }
            (total, duplicate)
        }
        K::ComponentBody | K::Body | K::NodeBody | K::FillSlot | K::Slot => {
            let mut total = 0usize;
            let mut duplicate = None;
            for child in syntax.children() {
                let (count, child_dup) = count_exclusive_parts(&child, target);
                if total == 1 && count >= 1 && duplicate.is_none() {
                    duplicate = child_dup.or(Some(child));
                } else if duplicate.is_none() {
                    duplicate = child_dup;
                }
                total += count;
            }
            (total, duplicate)
        }
        _ => (0, None),
    }
}

fn split_pane_root_violation(syntax: &SyntaxNode) -> Option<SyntaxNode> {
    match syntax.kind() {
        K::Node => {
            let node = ast::Node::cast(syntax.clone())?;
            let tag = node.name().map(name).unwrap_or_default();
            if (tag == "flow" && !is_false(actual(&node, "wrap"))) || is_true(actual(&node, "wrap"))
            {
                return Some(node.syntax().clone());
            }
            None
        }
        K::IfNode | K::MatchNode => branches(syntax)
            .flatten()
            .find_map(|body| split_pane_root_violation(&body)),
        K::ComponentBody | K::Body => syntax
            .children()
            .find_map(|child| split_pane_root_violation(&child)),
        _ => None,
    }
}

fn inline_margin(source: Source<'_>, node: &ast::Node) -> bool {
    [
        "margin",
        "margin_x",
        "margin_start",
        "margin_end",
        "margin_left",
        "margin_right",
    ]
    .into_iter()
    .filter_map(|property| actual(node, property))
    .any(|value| measure(source, &value).is_none_or(|(number, _)| number != 0.0))
}

fn sibling_supports(source: Source<'_>, child: &ast::Node, parent: &ast::Node, axis: Axis) -> bool {
    parent.items().any(|item| match item.syntax().kind() {
        K::Node => ast::Node::cast(item.syntax().clone()).is_some_and(|sibling| {
            if sibling.syntax().range() == child.syntax().range()
                || has_directive(&sibling, BuiltinDirective::Portal)
            {
                return false;
            }
            let size = node_size(source, &sibling, axis, main_axis(parent));
            if size.kind == Sizing::Fixed || size.min.is_some_and(|(value, _)| value > 0.0) {
                return true;
            }
            match sibling.name().map(name).as_deref() {
                Some("text" | "rich_text" | "image" | "icon") => sibling
                    .actuals()
                    .iter()
                    .flat_map(ast::Actuals::arguments)
                    .next()
                    .and_then(|argument| actual_value(&argument))
                    .and_then(|value| literal(&value))
                    .and_then(|token| fret_syntax::decode_string_literal(token.text()))
                    .is_none_or(|text| !text.is_empty()),
                _ => sibling.items().any(|item| {
                    matches!(
                        item.syntax().kind(),
                        K::Node | K::Slot | K::ForNode | K::IfNode | K::MatchNode
                    )
                }),
            }
        }),
        // A projected or conditional sibling can supply intrinsic size.
        K::Slot | K::ForNode | K::IfNode | K::MatchNode => true,
        _ => false,
    })
}

fn split_bounds(source: Source<'_>, expression: Expr) -> bool {
    let Some(Expr::Record(value)) = ungroup(expression) else {
        return true;
    };
    let mut min = false;
    let mut max = false;
    let has_spread = value.spreads().next().is_some();
    for field in value.fields() {
        match key(field.key()).as_deref() {
            Some("min") => min = true,
            Some("max") => {
                max = field.value().is_some_and(|value| {
                    dot(&value).as_deref() != Some("unbounded")
                        && measure(source, &value).is_none_or(|(_, unit)| unit != "%")
                });
                if !max {
                    return false;
                }
            }
            _ => {}
        }
    }
    has_spread || (min && max)
}

fn builtin_role(tag: &str) -> Option<&'static str> {
    let tag = tag.rsplit("::").next()?.to_ascii_lowercase();
    Some(match tag.as_str() {
        "button" | "basebutton" | "base_button" | "iconbutton" | "icon_button" => "button",
        "checkbox" | "check_box" => "checkbox",
        "switch" | "toggle" => "switch",
        "slider" | "scrubnumber" | "scrub_number" => "slider",
        "textinput" | "text_input" | "secrettextinput" | "secret_text_input" | "textbox" => {
            "textbox"
        }
        "combobox" | "combo_box" => "combobox",
        "radiobutton" | "radio_button" => "radio",
        "tab" | "tabbutton" => "tab",
        _ => return None,
    })
}

fn node_role(source: Source<'_>, node: &ast::Node) -> Option<String> {
    let a11y = actual(node, "a11y");
    if a11y.as_ref().and_then(dot).as_deref() == Some("decorative")
        || is_true(actual(node, "aria_hidden"))
    {
        return None;
    }
    let role = ["role", "aria_role", "a11y_role"]
        .into_iter()
        .find_map(|property| actual(node, property))
        .or_else(|| {
            let Expr::Record(record) = ungroup(a11y?)? else {
                return None;
            };
            record
                .fields()
                .find(|field| key(field.key()).as_deref() == Some("role"))?
                .value()
        })
        .as_ref()
        .and_then(dot);
    if let Some(role) = role {
        return builtin_role(&role).map(str::to_owned);
    }
    let tag = name(node.name()?);
    if let Some((_, component)) = source.resolve(&tag) {
        let controller = ast::Component::cast(component.clone())?
            .wraps()?
            .controller()
            .map(name)?;
        return builtin_role(&controller).map(str::to_owned);
    }
    builtin_role(&tag).map(str::to_owned)
}

fn pointer_handler(node: &ast::Node) -> bool {
    node.items()
        .filter_map(|item| ast::On::cast(item.syntax().clone()))
        .any(|on| {
            on.event()
                .and_then(|event| event.identifier())
                .is_some_and(|event| {
                    matches!(
                        event.text(),
                        "press" | "activate" | "click" | "tap" | "pointer_down" | "pointer_up"
                    )
                })
        })
}

#[derive(Clone, Copy)]
struct Layout<'a> {
    parent: Option<Parent<'a>>,
    rtl: bool,
    split: bool,
    component_has_open_dismiss: bool,
}

impl Lints<'_, '_> {
    fn walk_layout(&mut self, container: &SyntaxNode, layout: Layout<'_>) {
        for child in container.children() {
            match child.kind() {
                K::Node => {
                    if let Some(node) = ast::Node::cast(child) {
                        self.node(&node, layout);
                    }
                }
                K::Body
                | K::IfNode
                | K::ElseNode
                | K::MatchNode
                | K::NodeArm
                | K::ForNode
                | K::Slot
                | K::FillSlot => {
                    self.walk_layout(&child, layout);
                }
                _ => {}
            }
        }
    }

    fn node<'a>(&mut self, node: &'a ast::Node, mut layout: Layout<'a>) {
        let is_portal = has_directive(node, BuiltinDirective::Portal);
        if is_portal {
            layout.parent = None;
            layout.split = false;
        }
        let source = self.source;
        let tag = node.name().map(name).unwrap_or_default();
        let parent = layout.parent;
        let parent_main = parent.and_then(|parent| main_axis(parent.node));
        let sizes = Axis::BOTH.map(|axis| node_size(source, node, axis, parent_main));
        let mut definite = Axis::BOTH.map(|axis| match sizes[axis as usize].kind {
            Sizing::Fixed => true,
            Sizing::Stretch | Sizing::Relative => parent.is_none_or(|parent| parent.definite(axis)),
            Sizing::Auto => {
                parent.is_some_and(|parent| parent.definite(axis) && parent.cross_stretches(axis))
            }
            _ => false,
        });
        let site = node.syntax();
        if Controller::for_tag(&tag) == Some(Controller::SplitPane) && is_true(actual(node, "wrap"))
        {
            self.emit(
                "incompatible_controller_topology",
                site,
                "SplitPane requires a non-wrapping linear layout instead of wrap: true",
            );
        }
        for arg in node.actuals().iter().flat_map(ast::Actuals::arguments) {
            if let (Some(prop_key), Some(expr)) = (key(arg.key()), actual_value(&arg))
                && is_a11y_relation_prop(&prop_key)
                && expr_produces_string_literal(&expr)
            {
                self.emit(
                    "invalid_a11y_relation_ref",
                    arg.syntax(),
                    "accessibility relation properties expect a scoped &handle reference rather than a string literal",
                );
            }
        }
        for item in node
            .items()
            .filter(|item| item.syntax().kind() == K::WhenBlock)
        {
            for property in item.syntax().descendants().filter_map(ast::Property::cast) {
                if let (Some(prop_key), Some(expr)) = (key(property.key()), property.value())
                    && is_a11y_relation_prop(&prop_key)
                    && expr_produces_string_literal(&expr)
                {
                    self.emit(
                        "invalid_a11y_relation_ref",
                        property.syntax(),
                        "accessibility relation properties expect a scoped &handle reference rather than a string literal",
                    );
                }
            }
        }
        if is_portal && !layout.component_has_open_dismiss {
            let open_arg = node
                .actuals()
                .iter()
                .flat_map(ast::Actuals::arguments)
                .find(|arg| key(arg.key()).as_deref() == Some("open"));
            let portal_open = directives(node)
                .filter(|d| d.builtin() == Some(BuiltinDirective::Portal))
                .find_map(|d| named_argument(&d, "open"));
            let readonly_dynamic_open = open_arg
                .as_ref()
                .and_then(|arg| {
                    let writable = arg.binding().is_some_and(|b| {
                        matches!(
                            b.mode(),
                            Some(ast::BindingMode::Write | ast::BindingMode::Forward)
                        )
                    });
                    if writable {
                        return None;
                    }
                    let expr = actual_value(arg)?;
                    let static_bool =
                        literal(&expr).is_some_and(|tok| matches!(tok.text(), "true" | "false"));
                    (!static_bool).then_some(arg.syntax().clone())
                })
                .or_else(|| {
                    let expr = portal_open?;
                    let static_bool =
                        literal(&expr).is_some_and(|tok| matches!(tok.text(), "true" | "false"));
                    (!static_bool).then_some(expr.syntax().clone())
                });
            if let Some(open_site) = readonly_dynamic_open
                && !is_true(actual(node, "delegate_dismiss"))
                && !is_true(actual(node, "delegate_close"))
                && !node.body().is_some_and(|body| {
                    has_overlay_dismiss_event(body.syntax())
                        || subtree_has_close_route(body.syntax())
                })
            {
                self.emit(
                    "overlay_dismiss_deadlock",
                    &open_site,
                    "portal binds read-only open without a dismiss handler or close action",
                );
            }
        }
        if let Some(ratio) = actual(node, "aspect_ratio")
            && !literal(&ratio).is_some_and(|value| value.text() == "null")
        {
            if definite.into_iter().all(|v| v) {
                self.emit("aspect_ratio_overconstrained", ratio.syntax(), "both axes already have definite sizes, so aspect_ratio cannot derive either axis");
            } else if measure(source, &ratio)
                .is_some_and(|(value, unit)| unit.is_empty() && value > 0.0)
            {
                if definite[0] && sizes[1].kind == Sizing::Auto {
                    definite[1] = true;
                }
                if definite[1] && sizes[0].kind == Sizing::Auto {
                    definite[0] = true;
                }
            }
        }
        if let Some(parent) = parent {
            let spacer_collapse = tag == "spacer"
                && parent_main.is_some_and(|axis| {
                    sizes[axis as usize].empty_stretch()
                        && !parent.has_spread
                        && (parent.sizing[axis as usize].kind == Sizing::Fit
                            || (parent.sizing[axis as usize].kind == Sizing::Auto
                                && !parent.definite(axis)
                                && parent.has_grandparent))
                });
            if spacer_collapse
                || Axis::BOTH.into_iter().any(|axis| {
                    sizes[axis as usize].empty_stretch()
                        && parent.sizing[axis as usize].kind == Sizing::Fit
                        && !sibling_supports(source, node, parent.node, axis)
                })
            {
                self.emit("empty_stretch_in_fit", site, "a stretch child has no minimum or intrinsic sibling size inside this .fit parent");
            }
            if main_axis(parent.node) != Some(Axis::Inline)
                && is_true(actual(node, "truncate"))
                && inline_margin(source, node)
            {
                self.emit(
                    "truncate_with_inline_margin",
                    site,
                    "inline margin reduces the content width available for ellipsis truncation",
                );
            }
        }
        if tag == "scroll_view" {
            let scroll = actual(node, "axis").as_ref().and_then(dot);
            let unbounded = Axis::BOTH
                .into_iter()
                .filter(|axis| match scroll.as_deref() {
                    Some("both") => true,
                    Some("x") => *axis == Axis::Inline,
                    _ => *axis == Axis::Block,
                })
                .any(|axis| {
                    let size = sizes[axis as usize];
                    !definite[axis as usize]
                        && size.max.is_none()
                        && (size.kind == Sizing::Fit
                            || parent.is_some_and(|parent| {
                                parent.sizing[axis as usize].kind == Sizing::Fit
                                    && parent.sizing[axis as usize].max.is_none()
                            }))
                });
            if unbounded {
                self.emit(
                    "unbounded_scroll_viewport",
                    site,
                    "provide a finite bound on the viewport's scroll axis",
                );
            }
        }
        if let Some(split) = actual(node, "split_scope") {
            if layout.split || !split_bounds(source, split.clone()) {
                self.emit("split_scope_unbounded_lead", split.syntax(), "give the split scope explicit bounds and avoid nesting split scopes on the same layout spine");
            }
            layout.split = true;
        }
        layout.rtl = match actual(node, "direction").as_ref().and_then(dot).as_deref() {
            Some("rtl") => true,
            Some("ltr") => false,
            _ => layout.rtl,
        };
        if layout.rtl {
            for value in node.actuals().iter().flat_map(ast::Actuals::arguments) {
                if let (Some(key), Some(expr)) = (key(value.key()), actual_value(&value))
                    && physical_edge(&key, &expr)
                {
                    self.emit(
                        "physical_edge_in_rtl_project",
                        value.syntax(),
                        "use a logical start or end edge for this RTL layout",
                    );
                }
            }
            for item in node
                .items()
                .filter(|item| item.syntax().kind() == K::WhenBlock)
            {
                self.physical_properties(item.syntax());
            }
        }
        let role = node_role(source, node);
        if let Some(role) = &role
            && parent.is_some_and(|parent| node_role(source, parent.node).as_ref() == Some(role))
        {
            self.emit(
                "redundant_accessible_role",
                site,
                "this control repeats the interactive accessibility role of its wrapper",
            );
        }
        let hit = actual(node, "hit").as_ref().and_then(dot);
        if !matches!(hit.as_deref(), Some("none" | "passthrough"))
            && (role.is_some() || pointer_handler(node))
            && sizes.into_iter().any(Size::short_touch_target)
        {
            self.emit(
                "small_coarse_touch_target",
                site,
                "this interactive target is smaller than 44dp on at least one axis",
            );
        }
        if actual(node, "display").as_ref().and_then(dot).as_deref() != Some("contents") {
            let has_spread = node
                .actuals()
                .is_some_and(|actuals| actuals.spreads().next().is_some());
            layout.parent = Some(Parent {
                node,
                definite,
                sizing: sizes,
                cross_stretch: container_cross_stretch(node),
                has_spread,
                has_grandparent: parent.is_some(),
            });
        }
        if let Some(body) = node.body() {
            self.walk_layout(body.syntax(), layout);
        }
    }

    fn physical_properties(&mut self, body: &SyntaxNode) {
        for property in body.descendants().filter_map(ast::Property::cast) {
            if let (Some(key), Some(value)) = (key(property.key()), property.value())
                && physical_edge(&key, &value)
            {
                self.emit(
                    "physical_edge_in_rtl_project",
                    property.syntax(),
                    "use a logical start or end edge for this RTL layout",
                );
            }
        }
    }
}

fn user_token(query: &ast::Query) -> bool {
    query
        .path()
        .and_then(|path| path.head().next())
        .is_some_and(|head| !matches!(head.text(), "view" | "env"))
}

fn uses_geometry_token(property: String, expr: Expr) -> bool {
    property != "color"
        && property_caps(&property, Some(&expr)) & (CAP_LAYOUT | CAP_TYPOGRAPHY) != 0
        && expr
            .syntax()
            .descendants()
            .filter_map(ast::Query::cast)
            .any(|query| user_token(&query))
}

fn static_value(source: Source<'_>, expr: &Expr) -> bool {
    expr.syntax().descendants().all(|node| match node.kind() {
        K::NameExpr => ast::child::<ast::Name>(&node).map(name).is_some_and(|n| {
            source.resolve(&n).is_some_and(|(_, definition)| {
                matches!(
                    definition.kind(),
                    K::ConstDecl | K::PureAlias | K::Theme | K::Tokens
                )
            }) || n.rsplit_once("::").is_some_and(|(owner, _)| {
                source
                    .resolve(owner)
                    .is_some_and(|(_, definition)| definition.kind() == K::Enum)
            })
        }),
        K::CallExpr => ast::child::<ast::Name>(&node)
            .map(name)
            .is_some_and(|name| {
                matches!(
                    name.as_str(),
                    "linear_rgba"
                        | "srgba"
                        | "oklch"
                        | "with_alpha"
                        | "mix_color"
                        | "ratio"
                        | "min"
                        | "max"
                        | "clamp"
                        | "abs"
                        | "lerp"
                        | "sin"
                        | "cos"
                        | "atan2"
                )
            }),
        K::Query | K::Ref => false,
        _ => true,
    })
}

fn static_stops(source: Source<'_>, expr: Expr) -> bool {
    if static_value(source, &expr) {
        return true;
    }
    let Some(Expr::List(list)) = ungroup(expr) else {
        return false;
    };
    list.items().all(|stop| {
        let ast::ListItem::Value(stop) = stop else {
            return false;
        };
        let Some(Expr::Tuple(tuple)) = ungroup(stop) else {
            return false;
        };
        let mut elements = tuple.elements();
        let Some(color) = elements.next() else {
            return false;
        };
        let direct_token =
            matches!(ungroup(color.clone()), Some(Expr::Token(query)) if user_token(&query));
        (direct_token || static_value(source, &color))
            && elements.all(|position| static_value(source, &position))
    })
}

fn dynamic_gradient(source: Source<'_>, call: &ast::CallExpr) -> bool {
    let Some(tag) = call.name().map(name) else {
        return false;
    };
    let stops_index = match tag.as_str() {
        "linear_gradient" => 1,
        "radial_gradient" | "conic_gradient" => 0,
        _ => return false,
    };
    if source.resolve(&tag).is_some() {
        return false;
    }
    call.arguments().enumerate().any(|(index, arg)| {
        let field = key(arg.key());
        arg.value().is_some_and(|value| {
            if field.as_deref() == Some("stops") || (field.is_none() && index == stops_index) {
                !static_stops(source, value)
            } else {
                !static_value(source, &value)
            }
        })
    })
}

fn dynamic_theme(source: Source<'_>, expression: &Expr) -> bool {
    expression.syntax().descendants().any(|node| {
        let condition = match node.kind() {
            K::TernaryExpr => ast::TernaryExpr::cast(node).and_then(|expr| expr.operands().next()),
            K::MatchExpr => ast::MatchExpr::cast(node).and_then(|expr| expr.scrutinee()),
            _ => None,
        };
        condition.is_some_and(|condition| !static_value(source, &condition))
    })
}

impl Lints<'_, '_> {
    fn animation(&mut self, directive: &ast::DirectiveAttachment) {
        if named_argument(directive, "phase")
            .as_ref()
            .and_then(dot)
            .as_deref()
            != Some("exit")
        {
            return;
        }
        let argument = |key| named_argument(directive, key);
        let duration = argument("duration").and_then(|expr| milliseconds(self.source, &expr));
        let delay = match argument("delay") {
            Some(expr) => milliseconds(self.source, &expr),
            None => Some(0.0),
        };
        let iterations = match argument("iterations") {
            Some(expr) if dot(&expr).as_deref() == Some("infinite") => Some(f64::INFINITY),
            Some(expr) => measure(self.source, &expr)
                .and_then(|(value, unit)| unit.is_empty().then_some(value)),
            None => Some(1.0),
        };
        if iterations == Some(f64::INFINITY)
            || duration
                .zip(delay)
                .zip(iterations)
                .is_some_and(|((duration, delay), iterations)| {
                    delay + duration * iterations > 500.0
                })
        {
            self.emit(
                "exit_snapshot_long_duration",
                directive.syntax(),
                "this exit animation retains the detached snapshot for more than 500ms",
            );
        }
    }

    fn theme(&mut self, node: &ast::Node, directive: &ast::DirectiveAttachment) {
        let Some(expression) = named_argument(directive, "apply") else {
            return;
        };
        if !dynamic_theme(self.source, &expression) {
            return;
        }
        let repeated_scope = self.in_repeated_scope(node.syntax());
        if node.syntax().descendants().any(|node| {
            if !repeated_scope && !self.in_repeated_scope(&node) {
                return false;
            }
            match node.kind() {
                K::Actual => ast::Actual::cast(node).is_some_and(|arg| {
                    key(arg.key())
                        .zip(actual_value(&arg))
                        .is_some_and(|(key, expr)| uses_geometry_token(key, expr))
                }),
                K::Property => ast::Property::cast(node).is_some_and(|property| {
                    key(property.key())
                        .zip(property.value())
                        .is_some_and(|(key, expr)| uses_geometry_token(key, expr))
                }),
                K::CallExpr => ast::CallExpr::cast(node).is_some_and(|call| {
                    call.name().map(name).as_deref() == Some("span")
                        && call.arguments().any(|arg| {
                            key(arg.key())
                                .zip(arg.value())
                                .is_some_and(|(key, expr)| uses_geometry_token(key, expr))
                        })
                }),
                _ => false,
            }
        }) {
            self.emit(
                "theme_geom_invalidation_hotspot",
                directive.syntax(),
                "a dynamic theme switch reaches geometry tokens in repeated content",
            );
        }
    }

    fn choreography(&mut self, track: &ast::Track) {
        let mut duration = None;
        let mut exit = false;
        for field in track.fields() {
            match field.key().as_ref().map(|token| token.text()) {
                Some("duration") => {
                    duration = field
                        .value()
                        .and_then(|value| milliseconds(self.source, &value))
                }
                Some("phase") => {
                    exit = field.value().as_ref().and_then(dot).as_deref() == Some("exit")
                }
                _ => {}
            }
        }
        let offset = match track.offset().and_then(|offset| offset.value()) {
            Some(value) => milliseconds(self.source, &value),
            None => Some(0.0),
        };
        if exit
            && duration
                .zip(offset)
                .is_some_and(|(duration, offset)| duration + offset > 500.0)
        {
            self.emit(
                "exit_snapshot_long_duration",
                track.syntax(),
                "this exit track retains the detached snapshot for more than 500ms",
            );
        }
    }
}

pub(super) fn check_source_lints(
    program: &LinkedProgram,
    repeated: &BTreeMap<usize, Vec<(u32, u32)>>,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    for &module in program.emission_modules() {
        let Some(linked) = program.modules.get(module) else {
            continue;
        };
        let Some(package) = program.packages.get(linked.package) else {
            continue;
        };
        let rtl = rtl_package(&package.manifest);
        let mut lints = Lints {
            source: Source { program, module },
            manifest: &package.manifest,
            path: &linked.path,
            repeated: merged_ranges(repeated.get(&module).cloned().unwrap_or_default()),
            diagnostics,
        };
        for item in linked.ast.items() {
            if let Some(component) = ast::Component::cast(item.syntax().clone()) {
                let mut component_has_open_dismiss = component.parameters().is_some_and(|params| {
                    params.parameters().any(|param| {
                        matches!(
                            param.mode(),
                            ast::ParamMode::Inout | ast::ParamMode::RequiredInout
                        ) && param.name().map(name).as_deref() == Some("open")
                    })
                });
                if let Some(wraps) = component.wraps()
                    && let Some(controller_name) = wraps.controller().map(name)
                {
                    let bare = controller_name
                        .strip_prefix("headless::")
                        .unwrap_or(&controller_name);
                    if matches!(bare, "Tooltip" | "tooltip" | "HoverCard" | "hover_card") {
                        component_has_open_dismiss = true;
                    }
                }
                if let Some(RootController::Native(controller)) =
                    RootController::declared(&component)
                {
                    for item in component.items() {
                        if let Some(out) = ast::Out::cast(item.syntax().clone())
                            && let Some(out_name) = out.name().map(name)
                            && ((controller.property(&out_name).is_some()
                                && controller.output_type(&out_name).is_none())
                                || controller_stale_config_alias(controller, &out_name).is_some())
                        {
                            lints.emit(
                                "misplaced_controller_config",
                                out.syntax(),
                                "pass controller configuration properties on the wrapped root node instead of declaring an out port",
                            );
                        }
                    }
                    if controller == Controller::SplitPane
                        && let Some(body) = component.body()
                        && let Some(bad_root) = split_pane_root_violation(body.syntax())
                    {
                        lints.emit(
                            "incompatible_controller_topology",
                            &bad_root,
                            "SplitPane requires a non-wrapping linear root layout (row, col, or flow(wrap: false))",
                        );
                    }
                    if controller == Controller::Overlay
                        && let Some(body) = component.body()
                    {
                        for part in ["close", "trigger"] {
                            let (count, dup) = count_exclusive_parts(body.syntax(), part);
                            if count >= 2
                                && let Some(site) = dup
                            {
                                lints.emit(
                                    "overlay_dismiss_deadlock",
                                    &site,
                                    "overlay component declares multiple simultaneous exclusive trigger/close parts",
                                );
                            }
                        }
                    }
                }
                if let Some(body) = component.body() {
                    if has_overlay_dismiss_event(body.syntax()) {
                        component_has_open_dismiss = true;
                    }
                    lints.walk_layout(
                        body.syntax(),
                        Layout {
                            parent: None,
                            rtl,
                            split: false,
                            component_has_open_dismiss,
                        },
                    );
                }
            } else if rtl && matches!(item.syntax().kind(), K::Skin | K::ModOverride) {
                lints.physical_properties(item.syntax());
            }
            for node in item.syntax().descendants() {
                match node.kind() {
                    K::Node => {
                        if let Some(node) = ast::Node::cast(node) {
                            for directive in directives(&node)
                                .filter(|d| d.builtin() == Some(BuiltinDirective::Theme))
                            {
                                lints.theme(&node, &directive);
                            }
                        }
                    }
                    K::DirectiveAttachment => {
                        if let Some(directive) = ast::DirectiveAttachment::cast(node)
                            && directive.builtin() == Some(BuiltinDirective::Animation)
                        {
                            lints.animation(&directive);
                        }
                    }
                    K::Track => {
                        if let Some(track) = ast::Track::cast(node) {
                            lints.choreography(&track);
                        }
                    }
                    K::CallExpr if lints.in_repeated_scope(&node) => {
                        if let Some(call) = ast::CallExpr::cast(node)
                            && dynamic_gradient(lints.source, &call)
                        {
                            lints.emit("hot_list_dynamic_gradient", call.syntax(), "this repeated gradient requires a dynamic gradient slot per live item");
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
