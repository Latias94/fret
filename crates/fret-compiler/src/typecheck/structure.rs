//! Structural checks shared by component calls, static skins, and the Mod ABI.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use fret_syntax::ast::{self, AstNode, BindingMode, Expr, ParamMode};
use fret_syntax::{BuiltinDirective, SyntaxKind as K, SyntaxNode};

use crate::linker::LinkedProgram;
use crate::{CompilerDiagnostic, PackageRole};

use super::expr::PSEUDO_STATES;

#[path = "lints.rs"]
mod lints;

pub(crate) const CAP_LAYOUT: u8 = 1 << 0;
pub(crate) const CAP_PAINT: u8 = 1 << 1;
pub(crate) const CAP_COMPOSITE: u8 = 1 << 2;
pub(crate) const CAP_TYPOGRAPHY: u8 = 1 << 3;
pub(crate) const CAP_TRANSFORM: u8 = 1 << 4;
pub(crate) const CAP_MOTION: u8 = 1 << 5;
pub(crate) const CAP_A11Y: u8 = 1 << 6;
pub(crate) const CAP_HIT: u8 = 1 << 7;

const NATIVE_PART_CAPS: u8 = CAP_PAINT | CAP_TYPOGRAPHY | CAP_MOTION;
const MOD_CAPS: u8 = CAP_PAINT | CAP_COMPOSITE | CAP_TYPOGRAPHY | CAP_TRANSFORM | CAP_MOTION;

#[derive(Debug, Default)]
pub(crate) struct Structure {
    pub(crate) entries: BTreeMap<Site, Vec<String>>,
    pub(crate) row_template_entries: BTreeMap<Site, Vec<String>>,
    pub(crate) row_templates: Vec<(usize, String, String)>,
    pub(crate) internal_row_entries: BTreeSet<String>,
    pub(crate) export_parts: BTreeMap<(String, String), u8>,
    pub(crate) overrides: Vec<Override>,
    pub(super) verified_roots: BTreeMap<Site, ast::Node>,
    pub(super) delegated_only: BTreeSet<Site>,
    pub(super) component_order: Vec<Site>,
}

#[derive(Debug)]
pub(crate) struct Override {
    pub(crate) module: usize,
    pub(crate) component: String,
    pub(crate) part: String,
    pub(crate) caps: u8,
    pub(crate) body: SyntaxNode,
}

#[derive(Clone, Copy)]
pub(super) struct Source<'a> {
    pub(super) program: &'a LinkedProgram,
    pub(super) module: usize,
}

type Site = (usize, u32);

impl<'a> Source<'a> {
    fn at(self, node: &SyntaxNode) -> Site {
        (self.module, node.range().start)
    }

    pub(super) fn resolve(self, name: &str) -> Option<(Self, &'a SyntaxNode)> {
        let symbol = self.program.resolve(self.module, name)?;
        Some((
            Self {
                module: symbol.module,
                ..self
            },
            &symbol.node,
        ))
    }

    fn package(self) -> Option<usize> {
        self.program
            .modules
            .get(self.module)
            .map(|module| module.package)
    }

    fn role(self) -> Option<PackageRole> {
        Some(self.program.packages.get(self.package()?)?.manifest.role)
    }

    fn error(
        self,
        diagnostics: &mut Vec<CompilerDiagnostic>,
        code: &str,
        node: &SyntaxNode,
        message: impl Into<String>,
    ) {
        if let Some(module) = self.program.modules.get(self.module) {
            let range = node.range();
            let diagnostic = CompilerDiagnostic::error(
                code,
                &module.path,
                Some((range.start, range.end)),
                message,
            );
            // The syntax pass already diagnoses these two structural errors.
            if !matches!(code, "E414" | "E505")
                || !diagnostics.iter().any(|prior| {
                    prior.code == code
                        && prior.path == module.path
                        && prior
                            .span
                            .is_some_and(|(start, end)| start >= range.start && end <= range.end)
                })
            {
                diagnostics.push(diagnostic);
            }
        }
    }

    fn component(self, node: &ast::Node) -> Option<Site> {
        let (source, symbol) = self.resolve(&name(node.name()?))?;
        (symbol.kind() == K::Component).then(|| source.at(symbol))
    }
}

pub(super) fn name(value: ast::Name) -> String {
    value
        .segments()
        .map(|part| part.text().to_owned())
        .collect::<Vec<_>>()
        .join("::")
}

pub(super) fn key(value: Option<ast::SurfaceKey>) -> Option<String> {
    Some(value?.identifier()?.text().to_owned())
}

fn expr_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Name(value) => value.name().map(name),
        Expr::Group(value) => expr_name(&value.expression()?),
        _ => None,
    }
}

pub(super) fn ungroup(mut expression: Expr) -> Option<Expr> {
    while let Expr::Group(group) = expression {
        expression = group.expression()?;
    }
    Some(expression)
}

pub(super) fn dot(expression: &Expr) -> Option<String> {
    let Expr::DotEnum(value) = ungroup(expression.clone())? else {
        return None;
    };
    Some(value.member()?.text().to_owned())
}

pub(super) fn literal(expression: &Expr) -> Option<fret_syntax::SyntaxToken> {
    let Expr::Literal(value) = ungroup(expression.clone())? else {
        return None;
    };
    value.value()
}

pub(super) fn named_argument(directive: &ast::DirectiveAttachment, name: &str) -> Option<Expr> {
    directive
        .payload()?
        .arguments()
        .find(|arg| key(arg.key()).as_deref() == Some(name))?
        .value()
}

pub(super) fn actual_value(actual: &ast::Actual) -> Option<Expr> {
    actual
        .binding()
        .and_then(|binding| binding.expression())
        .or_else(|| actual.expression())
}

pub(super) fn actual(node: &ast::Node, name: &str) -> Option<Expr> {
    node.actuals()?
        .arguments()
        .filter(|arg| key(arg.key()).as_deref() == Some(name))
        .filter_map(|arg| actual_value(&arg))
        .last()
}

pub(super) fn directives(node: &ast::Node) -> impl Iterator<Item = ast::DirectiveAttachment> + '_ {
    node.directives().chain(
        node.items()
            .filter_map(|item| ast::Directive::cast(item.syntax().clone())?.attachment()),
    )
}

pub(super) fn has_directive(node: &ast::Node, kind: BuiltinDirective) -> bool {
    directives(node).any(|directive| directive.builtin() == Some(kind))
}

fn capabilities(
    source: Source<'_>,
    args: ast::TypeArgs,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> u8 {
    args.capabilities().fold(0, |mask, value| {
        let bit = match name(value.clone()).as_str() {
            "Layout" => CAP_LAYOUT,
            "Paint" => CAP_PAINT,
            "Composite" => CAP_COMPOSITE,
            "Typography" => CAP_TYPOGRAPHY,
            "Transform" => CAP_TRANSFORM,
            "Motion" => CAP_MOTION,
            "A11y" => CAP_A11Y,
            "Hit" => CAP_HIT,
            _ => {
                source.error(
                    diagnostics,
                    "E412",
                    value.syntax(),
                    "unknown style capability",
                );
                0
            }
        };
        mask | bit
    })
}

pub(super) fn property_caps(property: &str, expression: Option<&Expr>) -> u8 {
    match property {
        "bg" | "bg_clip" | "bg_image" | "outline" | "opacity" | "fill" | "fit" | "sampling"
        | "pixel_snap" | "cursor" | "visible" | "border_style" | "stroke_width" => CAP_PAINT,
        "backdrop_blur"
        | "backdrop_saturation"
        | "box_shadow"
        | "clip_path"
        | "blend_mode"
        | "isolation"
        | "color_matrix"
        | "filter" => CAP_COMPOSITE,
        "color" | "font_family" | "font_size" | "font_weight" | "line_height" | "text_align"
        | "font_style" | "font_numeric" | "letter_spacing" | "lang" | "overflow_wrap"
        | "text_style" | "max_lines" | "truncate" | "text_outline" | "text_shadow"
        | "visible_ratio" | "visible_chars" | "visible_chars_mode" | "text_effect" => {
            CAP_TYPOGRAPHY
        }
        "transform" | "x" | "y" | "rotate" | "scale" | "scale_x" | "scale_y" | "pivot"
        | "origin_x" | "origin_y" | "mirror_rtl" => CAP_TRANSFORM,
        "a11y" | "role" | "tab_index" => CAP_A11Y,
        "hit" | "hit_slop" | "touch_action" | "forward_focus" | "clear_text" => CAP_HIT,
        "w" | "h" | "size" | "len" | "min" | "max" | "aspect_ratio" | "display" | "overflow"
        | "overflow_x" | "overflow_y" | "direction" | "dir" | "wrap" | "z_index" | "align_x"
        | "align_y" | "distribute" | "cross_stretch" | "align" | "self_align" | "self_align_x"
        | "self_align_y" | "self_cross_align" | "anchor" | "offset_x" | "offset_y" | "cols"
        | "rows" | "grid_col" | "grid_row" | "col_span" | "row_span" | "split_scope" | "pad"
        | "reverse" | "padding" | "margin" | "gap" | "safe_area" | "axis" | "overscroll"
        | "ensure_visible_key" => CAP_LAYOUT,
        name if name.starts_with("aria_") || name.starts_with("a11y_") => CAP_A11Y,
        name if name.starts_with("radius") => CAP_PAINT,
        name if name.starts_with("pad_")
            || name.starts_with("margin_")
            || name.starts_with("gap_") =>
        {
            CAP_LAYOUT
        }
        name if name == "border" || name.starts_with("border_") => {
            if name.ends_with("_color") {
                CAP_PAINT
            } else if name.ends_with("_width") {
                CAP_LAYOUT
            } else if let Some(Expr::Record(record)) = expression.cloned().and_then(ungroup) {
                record.items().fold(0, |caps, field| {
                    caps | match field {
                        ast::RecordEntry::Field(field) => match key(field.key()).as_deref() {
                            Some("color") => CAP_PAINT,
                            Some("width") => CAP_LAYOUT,
                            _ => CAP_PAINT | CAP_LAYOUT,
                        },
                        ast::RecordEntry::Spread(_) => CAP_PAINT | CAP_LAYOUT,
                    }
                })
            } else {
                CAP_PAINT | CAP_LAYOUT
            }
        }
        _ => 0,
    }
}

fn subset(
    source: Source<'_>,
    diagnostics: &mut Vec<CompilerDiagnostic>,
    node: &SyntaxNode,
    requested: u8,
    granted: u8,
) {
    if requested & !granted != 0 {
        source.error(
            diagnostics,
            "E412",
            node,
            format!("style capabilities {requested:#04x} exceed the granted set {granted:#04x}"),
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Channel {
    Writable,
    MaybeWritable,
    Value,
}

fn binders(node: &SyntaxNode) -> impl Iterator<Item = String> {
    node.descendants()
        .filter_map(ast::LocalBind::cast)
        .filter_map(|binder| {
            let identifier = binder.identifier()?;
            (identifier.text() != "_").then(|| identifier.text().to_owned())
        })
}

pub(super) fn place_name(mut expression: Expr) -> Option<String> {
    loop {
        expression = match expression {
            Expr::Group(group) => group.expression()?,
            Expr::Field(field) if !field.is_optional() => field.receiver()?,
            Expr::Index(index) if !index.is_optional() => index.receiver()?,
            Expr::Name(value) => return value.name().map(name),
            _ => return None,
        };
    }
}

struct Channels<'a, 'd> {
    source: Source<'a>,
    components: &'d Components,
    diagnostics: &'d mut Vec<CompilerDiagnostic>,
    scopes: Vec<BTreeMap<String, Channel>>,
}

impl Channels<'_, '_> {
    fn resolve(&self, name: &str) -> Channel {
        if let Some(channel) = self.scopes.iter().rev().find_map(|scope| scope.get(name)) {
            return *channel;
        }
        match self
            .source
            .resolve(name)
            .map(|(_, definition)| definition.clone())
        {
            Some(definition) if definition.kind() == K::State => Channel::Writable,
            Some(definition)
                if ast::Extern::cast(definition.clone())
                    .is_some_and(|value| !value.is_readonly()) =>
            {
                Channel::Writable
            }
            _ => Channel::Value,
        }
    }

    fn error(&mut self, node: &SyntaxNode, message: impl Into<String>) {
        self.source.error(self.diagnostics, "E407", node, message);
    }

    fn binding(
        &mut self,
        node: &SyntaxNode,
        mode: BindingMode,
        place: Option<ast::Writable>,
        expr: Option<Expr>,
    ) {
        match mode {
            BindingMode::Write => {
                if place
                    .and_then(|place| place.root())
                    .map(name)
                    .is_none_or(|root| self.resolve(&root) != Channel::Writable)
                {
                    self.error(node, "<=> requires an unconditionally writable place");
                }
            }
            BindingMode::Forward => {
                let mut tail = expr;
                while let Some(Expr::Binary(binary)) = tail.and_then(ungroup) {
                    if binary
                        .operator()
                        .is_none_or(|operator| operator.kind() != K::Coalesce)
                    {
                        break;
                    }
                    let mut operands = binary.operands();
                    let Some(head) = operands.next() else { break };
                    match place_name(head.clone()).map(|root| self.resolve(&root)) {
                        Some(Channel::Writable) => {
                            self.error(
                                head.syntax(),
                                "a writable channel makes the following ?? branch unreachable",
                            );
                            break;
                        }
                        Some(Channel::MaybeWritable) => tail = operands.next(),
                        _ => break, // The remaining expression is ordinary nullable coalescing.
                    }
                }
            }
            BindingMode::Read => {}
        }
    }

    fn call(&mut self, node: &ast::Node) {
        let callee = self
            .source
            .component(node)
            .and_then(|site| self.components.get(&site));
        let mut supplied = BTreeSet::new();
        for value in node.actuals().iter().flat_map(ast::Actuals::arguments) {
            let Some(binding) = value.binding() else {
                continue;
            };
            let Some(mode) = binding.mode() else { continue };
            if let Some(key) = key(value.key()) {
                let formal = callee.and_then(|callee| callee.params.get(&key));
                match formal {
                    Some(ParamMode::RequiredInout) if mode != BindingMode::Write => {
                        self.error(
                            binding.syntax(),
                            format!("required inout `{key}` accepts only <=>"),
                        );
                    }
                    Some(ParamMode::Input) if mode != BindingMode::Read => {
                        self.error(
                            binding.syntax(),
                            format!("input `{key}` accepts only a read binding"),
                        );
                    }
                    _ => {}
                }
                supplied.insert(key);
            }
            self.binding(
                binding.syntax(),
                mode,
                binding.writable(),
                binding.expression(),
            );
        }
        if let Some(callee) = callee {
            for (parameter, mode) in &callee.params {
                if *mode == ParamMode::RequiredInout && !supplied.contains(parameter) {
                    self.error(
                        node.syntax(),
                        format!("required inout `{parameter}` must be bound with <=>"),
                    );
                }
            }
        }
    }

    fn write_intent(&mut self, target: &ast::ChannelTarget) {
        let mut places = target.places().peekable();
        while let Some(place) = places.next() {
            match place.root().map(name).map(|root| self.resolve(&root)) {
                Some(Channel::Writable) if places.peek().is_some() => {
                    self.error(
                        place.syntax(),
                        "a writable channel makes the following ?? branch unreachable",
                    );
                    break;
                }
                Some(Channel::Writable | Channel::MaybeWritable) => {}
                _ => self.error(
                    place.syntax(),
                    "write_intent requires a writable or optional channel",
                ),
            }
        }
    }

    fn local(&mut self, name: String, channel: Channel) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, channel);
        }
    }

    fn block(&mut self, body: &SyntaxNode, locals: impl IntoIterator<Item = String>) {
        self.scopes.push(
            locals
                .into_iter()
                .map(|name| (name, Channel::Value))
                .collect(),
        );
        for node in body.children() {
            self.walk(node);
        }
        self.scopes.pop();
    }

    fn walk(&mut self, node: SyntaxNode) {
        match node.kind() {
            K::Node => {
                if let Some(node) = ast::Node::cast(node) {
                    self.call(&node);
                    if let Some(body) = node.body() {
                        self.block(body.syntax(), []);
                    }
                }
            }
            K::Provide => {
                if let Some(provide) = ast::Provide::cast(node)
                    && let Some(mode) = provide.binding_mode()
                {
                    self.binding(
                        provide.syntax(),
                        mode,
                        provide.writable(),
                        provide.expression(),
                    );
                }
            }
            K::Consume => {
                if let Some(consume) = ast::Consume::cast(node)
                    && let Some(local) = consume.local_name()
                {
                    let channel = if consume.is_inout() {
                        Channel::MaybeWritable
                    } else {
                        Channel::Value
                    };
                    self.local(name(local), channel);
                }
            }
            K::Let => {
                if let Some(pattern) = ast::Let::cast(node).and_then(|value| value.pattern()) {
                    for binder in binders(pattern.syntax()) {
                        self.local(binder, Channel::Value);
                    }
                }
            }
            K::EmitOp => {
                if let Some(target) = ast::EmitOp::cast(node).and_then(|emit| emit.channel_target())
                {
                    self.write_intent(&target);
                }
            }
            K::Slot | K::ElseNode | K::ElseHandler | K::MatchNode | K::MatchHandler => {
                for child in node.children() {
                    self.walk(child);
                }
            }
            K::ForNode
            | K::IfNode
            | K::IfHandler
            | K::NodeArm
            | K::HandlerArm
            | K::FillSlot
            | K::On => {
                let locals: Vec<_> = node
                    .children()
                    .filter(|child| {
                        matches!(
                            child.kind(),
                            K::LetPattern | K::IfCond | K::Pattern | K::FillArg | K::BindField
                        )
                    })
                    .flat_map(|child| {
                        if let Some(condition) = ast::IfCond::cast(child.clone()) {
                            return condition
                                .let_condition()
                                .and_then(|value| value.pattern())
                                .map(|pattern| binders(pattern.syntax()).collect())
                                .unwrap_or_default();
                        }
                        binders(&child).collect::<Vec<_>>()
                    })
                    .collect();
                self.scopes.push(
                    locals
                        .into_iter()
                        .map(|name| (name, Channel::Value))
                        .collect(),
                );
                for child in node
                    .children()
                    .filter(|child| !matches!(child.kind(), K::ElseNode | K::ElseHandler))
                {
                    self.walk(child);
                }
                self.scopes.pop();
                for child in node
                    .children()
                    .filter(|child| matches!(child.kind(), K::ElseNode | K::ElseHandler))
                {
                    self.walk(child);
                }
            }
            K::Body | K::Handler => self.block(&node, []),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cardinality {
    pub(super) min: u8,
    pub(super) max: u8,
}

impl Cardinality {
    pub(super) const ZERO: Self = Self { min: 0, max: 0 };
    pub(super) const ONE: Self = Self { min: 1, max: 1 };
    pub(super) const ANY: Self = Self { min: 0, max: 2 };

    pub(super) fn add(self, other: Self) -> Self {
        Self {
            min: (self.min + other.min).min(2),
            max: (self.max + other.max).min(2),
        }
    }

    pub(super) fn either(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SlotConfig {
    anchor: bool,
    handle: Option<String>,
    part: Option<String>,
}

#[derive(Clone, Debug)]
struct Slot {
    config: SlotConfig,
    params: Vec<(String, Option<String>)>,
    repeated: bool,
    exact: bool,
    can_omit: bool,
    part_caps: u8,
    fallback: Cardinality,
}

type Slots = BTreeMap<String, Slot>;

#[derive(Debug)]
struct Component {
    params: BTreeMap<String, ParamMode>,
    root_caps: Option<u8>,
    verified_root: Option<u32>,
    root_lacks_portal_host: bool,
    slots: Slots,
    parts: BTreeMap<String, u8>,
    roots: Cardinality,
    root_slot: Option<String>,
}

type Components = BTreeMap<Site, Component>;

fn flow_item(node: &SyntaxNode) -> bool {
    matches!(
        node.kind(),
        K::Node | K::IfNode | K::MatchNode | K::ForNode | K::Slot
    )
}

// Each element is one alternative. `None` is the implicit empty else branch.
pub(super) fn branches(node: &SyntaxNode) -> impl Iterator<Item = Option<SyntaxNode>> {
    if let Some(value) = ast::IfNode::cast(node.clone()) {
        return vec![
            value.then_body().map(|body| body.syntax().clone()),
            value.else_branch().and_then(|otherwise| {
                otherwise
                    .body()
                    .map(|body| body.syntax().clone())
                    .or_else(|| otherwise.if_node().map(|branch| branch.syntax().clone()))
            }),
        ]
        .into_iter();
    }
    ast::MatchNode::cast(node.clone())
        .into_iter()
        .flat_map(|value| {
            value
                .arms()
                .map(|arm| arm.body().map(|body| body.syntax().clone()))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .into_iter()
}

#[derive(Debug)]
struct Fill {
    name: String,
    explicit: Option<ast::FillSlot>,
    nodes: Vec<SyntaxNode>,
}

impl Fill {
    fn span(&self) -> Option<(u32, u32)> {
        Some((
            self.nodes.first()?.range().start,
            self.nodes.last()?.range().end,
        ))
    }

    fn relay(&self) -> bool {
        self.explicit
            .as_ref()
            .is_some_and(|fill| fill.arguments().any(|arg| arg.is_relay()))
    }
}

fn fills(node: &ast::Node) -> Vec<Fill> {
    let mut fills = Vec::new();
    let Some(body) = node.body() else {
        return fills;
    };
    let mut free = Vec::new();
    let mut has_items = false;
    for item in body.items() {
        has_items = true;
        if let Some(explicit) = ast::FillSlot::cast(item.syntax().clone()) {
            let nodes = explicit
                .body()
                .into_iter()
                .flat_map(|body| body.syntax().children().collect::<Vec<_>>())
                .collect();
            fills.push(Fill {
                name: key(explicit.name()).unwrap_or_default(),
                explicit: Some(explicit),
                nodes,
            });
        } else if flow_item(item.syntax()) {
            free.push(item.syntax().clone());
        }
    }
    if !free.is_empty() || !has_items {
        fills.push(Fill {
            name: String::new(),
            explicit: None,
            nodes: free,
        });
    }
    fills
}

struct Flow<'a, 's> {
    source: Source<'a>,
    components: &'s Components,
    slots: &'s Slots,
}

impl Flow<'_, '_> {
    fn items(&self, items: impl IntoIterator<Item = SyntaxNode>) -> Cardinality {
        items
            .into_iter()
            .fold(Cardinality::ZERO, |count, item| count.add(self.one(&item)))
    }

    fn one(&self, node: &SyntaxNode) -> Cardinality {
        match node.kind() {
            K::Node => {
                ast::Node::cast(node.clone()).map_or(Cardinality::ANY, |node| self.node(&node))
            }
            K::IfNode | K::MatchNode => branches(node)
                .map(|body| body.map_or(Cardinality::ZERO, |body| self.one(&body)))
                .reduce(Cardinality::either)
                .unwrap_or(Cardinality::ZERO),
            K::Body | K::NodeBody | K::ComponentBody => self.items(node.children()),
            K::ForNode => Cardinality::ANY,
            K::Slot => ast::Slot::cast(node.clone()).map_or(Cardinality::ANY, |slot| {
                let name = key(slot.key()).unwrap_or_default();
                if self.slots.get(&name).is_some_and(|contract| contract.exact) {
                    Cardinality::ONE
                } else {
                    Cardinality::ANY
                }
            }),
            _ => Cardinality::ZERO,
        }
    }

    fn node(&self, node: &ast::Node) -> Cardinality {
        if has_directive(node, BuiltinDirective::Portal) {
            return Cardinality::ZERO;
        }
        if actual(node, "display")
            .and_then(|value| dot(&value))
            .as_deref()
            == Some("contents")
        {
            return node
                .body()
                .map_or(Cardinality::ZERO, |body| self.one(body.syntax()));
        }
        self.source
            .component(node)
            .and_then(|callee| self.components.get(&callee))
            .map_or(Cardinality::ONE, |callee| {
                if let Some(slot) = &callee.root_slot {
                    if let Some(fill) = fills(node).into_iter().find(|fill| fill.name == *slot) {
                        return self.items(fill.nodes);
                    }
                    return callee
                        .slots
                        .get(slot)
                        .map_or(Cardinality::ANY, |slot| slot.fallback);
                }
                callee.roots
            })
    }
}

fn slot_label(name: &str) -> &str {
    if name.is_empty() { "(default)" } else { name }
}

// This check compares known storage types. Nominal and expression checking
// remains responsible for contextual typing and unknown types.
fn slot_value_type(source: Source<'_>, component: &ast::Component, expr: Expr) -> Option<String> {
    let value = ungroup(expr)?;
    let ty = match value {
        Expr::Literal(value) => {
            let token = value.value()?;
            match token.kind() {
                K::String | K::Raw => "String",
                K::Color => "Color",
                K::Ident if token.text() != "null" => "Bool",
                K::NumCandidate => match split_numeric(token.text())?.1 {
                    "u64" => "u64",
                    "ms" | "s" => "Duration",
                    "deg" | "rad" | "turn" => "Angle",
                    "x" => "RatioScale",
                    "px" | "dp" | "rem" | "vw" | "vh" | "vmin" | "vmax" => "Length",
                    "" if token.text().contains('.') => "Number",
                    "" => "Int",
                    _ => return None,
                },
                _ => return None,
            }
        }
        Expr::Name(value) => {
            let identifier = name(value.name()?);
            let ty = component
                .parameters()
                .into_iter()
                .flat_map(|params| params.parameters().collect::<Vec<_>>())
                .find(|param| param.name().map(name).as_ref() == Some(&identifier))
                .and_then(|param| param.type_expr())
                .or_else(|| {
                    source
                        .resolve(&identifier)
                        .and_then(|(_, node)| ast::child::<ast::TypeExpr>(node))
                })?;
            let type_name = name(ty.name()?);
            let nullable = ty.is_nullable();
            // A source spelling alone cannot equate or distinguish nominal aliases.
            return matches!(
                type_name.as_str(),
                "String"
                    | "Color"
                    | "Bool"
                    | "u64"
                    | "Int"
                    | "Number"
                    | "Duration"
                    | "Angle"
                    | "Ratio"
                    | "RatioScale"
                    | "Length"
            )
            .then(|| {
                if nullable {
                    format!("{type_name}?")
                } else {
                    type_name
                }
            });
        }
        Expr::Prefix(value) if value.operator()?.kind() == K::Bang => "Bool",
        Expr::Prefix(value) => return slot_value_type(source, component, value.operand()?),
        Expr::Binary(value)
            if matches!(
                value.operator()?.kind(),
                K::And | K::Or | K::Lt | K::Le | K::Gt | K::Ge | K::EqEq | K::NotEq
            ) =>
        {
            "Bool"
        }
        Expr::Format(_) => "String",
        _ => return None,
    };
    Some(ty.to_owned())
}

fn slot_from_decl(
    source: Source<'_>,
    component: &ast::Component,
    declaration: &ast::Slot,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Slot {
    let mut config = SlotConfig::default();
    let mut params = Vec::new();
    let mut keys = BTreeSet::new();
    for arg in declaration
        .arguments()
        .into_iter()
        .flat_map(|args| args.arguments().collect::<Vec<_>>())
    {
        let Some(parameter) = key(arg.key()).or_else(|| arg.parameter().map(name)) else {
            continue;
        };
        if !keys.insert(parameter.clone()) {
            source.error(
                diagnostics,
                "E410",
                arg.syntax(),
                format!("duplicate slot argument `{parameter}`"),
            );
        }
        match parameter.as_str() {
            "anchor" => config.anchor = arg.is_anchor(),
            "handle" => {
                config.handle = arg
                    .reference()
                    .and_then(|reference| reference.name())
                    .map(|token| token.text().to_owned())
            }
            "part" => config.part = key(arg.part()),
            "relay" => source.error(
                diagnostics,
                "E410",
                arg.syntax(),
                "relay is reserved for fill arguments",
            ),
            _ => params.push((
                parameter,
                arg.expression()
                    .and_then(|expr| slot_value_type(source, component, expr)),
            )),
        }
    }
    let exact = config.anchor || config.handle.is_some() || config.part.is_some();
    Slot {
        config,
        params,
        exact,
        repeated: false,
        can_omit: declaration.body().is_some(),
        part_caps: 0,
        fallback: Cardinality::ZERO,
    }
}

fn merge_slots(
    source: Source<'_>,
    site: &SyntaxNode,
    slots: &mut Slots,
    other: Slots,
    exclusive: bool,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    for (name, mut incoming) in other {
        if let Some(known) = slots.get_mut(&name) {
            let compatible =
                known.config == incoming.config
                    && known.params.len() == incoming.params.len()
                    && known.params.iter().zip(&incoming.params).all(
                        |((left, lhs), (right, rhs))| {
                            left == right && (lhs.is_none() || rhs.is_none() || lhs == rhs)
                        },
                    );
            if !exclusive || !compatible {
                let label = slot_label(&name);
                let message = if exclusive {
                    format!("slot `{label}` has different contracts across branches")
                } else {
                    format!("slot `{label}` can occur at multiple sites in the same branch")
                };
                source.error(diagnostics, "E410", site, message);
            }
            for ((_, lhs), (_, rhs)) in known.params.iter_mut().zip(&mut incoming.params) {
                if lhs.is_none() {
                    *lhs = rhs.take();
                }
            }
            known.repeated |= incoming.repeated;
            known.exact |= incoming.exact;
            known.can_omit &= incoming.can_omit;
        } else {
            slots.insert(name, incoming);
        }
    }
}

fn collect_slots(
    source: Source<'_>,
    component: &ast::Component,
    node: &SyntaxNode,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Slots {
    let mut slots = Slots::new();
    let alternatives = matches!(node.kind(), K::IfNode | K::MatchNode);
    if let Some(slot) = ast::Slot::cast(node.clone()) {
        slots.insert(
            key(slot.key()).unwrap_or_default(),
            slot_from_decl(source, component, &slot, diagnostics),
        );
    }
    let children: Vec<_> = if alternatives {
        branches(node).flatten().collect()
    } else {
        node.children()
            .filter(|child| {
                flow_item(child) || matches!(child.kind(), K::Body | K::NodeBody | K::FillSlot)
            })
            .collect()
    };
    for child in children {
        let other = collect_slots(source, component, &child, diagnostics);
        merge_slots(source, &child, &mut slots, other, alternatives, diagnostics);
    }
    if node.kind() == K::ForNode {
        for slot in slots.values_mut() {
            slot.repeated = true;
        }
    }
    slots
}

fn validate_fill_params(
    source: Source<'_>,
    fill: &ast::FillSlot,
    slot: &Slot,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let mut named = BTreeSet::new();
    let mut count = 0;
    let mut relay = false;
    let mut valid = true;
    for arg in fill.arguments() {
        if arg.is_relay() {
            valid &= !relay;
            relay = true;
        } else {
            count += 1;
            if let Some(name) = key(arg.key()) {
                valid &= slot.params.iter().any(|(param, _)| *param == name) && named.insert(name);
            }
        }
    }
    if !valid || (!named.is_empty() && named.len() != count) || count != slot.params.len() {
        source.error(
            diagnostics,
            "E410",
            fill.syntax(),
            "fill binders do not match the slot parameters",
        );
    }
}

pub(super) fn parent_nodes(node: &SyntaxNode) -> impl Iterator<Item = ast::Node> + '_ {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .filter_map(|parent| ast::Node::cast(parent.clone()))
}

fn check_slot_root(
    flow: &Flow<'_, '_>,
    slot: &Slot,
    owner: &SyntaxNode,
    nodes: &[SyntaxNode],
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let count = flow.items(nodes.iter().cloned());
    if slot.exact && count != Cardinality::ONE {
        flow.source.error(
            diagnostics,
            "E410",
            owner,
            "this slot requires exactly one flow root",
        );
    }
    if slot.config.part.is_some() {
        for child in nodes {
            for root in flow_roots(child) {
                if let Some(callee) = flow
                    .source
                    .component(&root)
                    .and_then(|site| flow.components.get(&site))
                {
                    root_style(flow.source, &root, callee, slot.part_caps, diagnostics);
                }
            }
        }
    }
}

fn flow_roots(node: &SyntaxNode) -> Vec<ast::Node> {
    let mut pending = vec![node.clone()];
    let mut output = Vec::new();
    while let Some(item) = pending.pop() {
        match item.kind() {
            K::Node => {
                if let Some(node) = ast::Node::cast(item)
                    && !has_directive(&node, BuiltinDirective::Portal)
                {
                    if actual(&node, "display")
                        .and_then(|value| dot(&value))
                        .as_deref()
                        == Some("contents")
                    {
                        pending.extend(
                            node.body()
                                .into_iter()
                                .flat_map(|body| body.syntax().children().collect::<Vec<_>>()),
                        );
                    } else {
                        output.push(node);
                    }
                }
            }
            K::IfNode | K::MatchNode => pending.extend(branches(&item).flatten()),
            K::Body | K::NodeBody => pending.extend(item.children()),
            _ => {}
        }
    }
    output
}

fn check_fills(
    flow: &Flow<'_, '_>,
    node: &ast::Node,
    callee: &Component,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let mut supplied = BTreeSet::new();
    for fill in fills(node) {
        let report = fill
            .explicit
            .as_ref()
            .map_or_else(|| node.syntax(), AstNode::syntax);
        let Some(slot) = callee.slots.get(&fill.name) else {
            let code = if fill.explicit.is_none() && !fill.nodes.is_empty() {
                "E_NO_DEFAULT_SLOT"
            } else {
                "E410"
            };
            if fill.explicit.is_some() || !fill.nodes.is_empty() {
                flow.source.error(
                    diagnostics,
                    code,
                    report,
                    format!("component has no slot `{}`", slot_label(&fill.name)),
                );
            }
            continue;
        };
        if !supplied.insert(fill.name.clone()) {
            flow.source.error(
                diagnostics,
                "E410",
                report,
                format!("slot `{}` is filled more than once", slot_label(&fill.name)),
            );
        }
        if let Some(explicit) = &fill.explicit {
            validate_fill_params(flow.source, explicit, slot, diagnostics);
        }
        check_slot_root(flow, slot, report, &fill.nodes, diagnostics);
    }
    for (name, slot) in &callee.slots {
        if slot.exact && !slot.can_omit && !supplied.contains(name) {
            flow.source.error(
                diagnostics,
                "E410",
                node.syntax(),
                format!("slot `{}` requires a fill", slot_label(name)),
            );
        }
    }
}

fn root_style(
    source: Source<'_>,
    node: &ast::Node,
    callee: &Component,
    caps: u8,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    if let Some(grant) = callee
        .root_caps
        .filter(|_| callee.roots == Cardinality::ONE)
    {
        subset(source, diagnostics, node.syntax(), caps, grant);
    } else {
        source.error(
            diagnostics,
            "E412",
            node.syntax(),
            "caller root styling requires a single root and an explicit ...root: Props grant",
        );
    }
}

fn repeated_fills(
    source: Source<'_>,
    components: &Components,
    component: &ast::Component,
    slots: &mut Slots,
) -> Vec<(u32, u32)> {
    let mut scopes = Vec::new();
    for item in component.syntax().descendants() {
        if item.kind() == K::ForNode {
            if let Some(body) = ast::ForNode::cast(item).and_then(|loop_node| loop_node.body()) {
                let range = body.syntax().range();
                scopes.push((range.start, range.end));
            }
        } else if let Some(node) = ast::Node::cast(item)
            && let Some(callee) = source
                .component(&node)
                .and_then(|site| components.get(&site))
        {
            for fill in fills(&node) {
                let Some(destination) = callee.slots.get(&fill.name) else {
                    continue;
                };
                if destination.repeated
                    && let Some(span) = fill.span()
                {
                    scopes.push(span);
                }
                if fill.relay() || destination.repeated {
                    for upstream in fill
                        .nodes
                        .iter()
                        .flat_map(SyntaxNode::descendants)
                        .filter_map(ast::Slot::cast)
                    {
                        if let Some(slot) = slots.get_mut(&key(upstream.key()).unwrap_or_default())
                        {
                            slot.repeated |= destination.repeated;
                            if fill.relay() {
                                slot.exact |= destination.exact;
                                slot.part_caps |= destination.part_caps;
                                if slot.config.part.is_none() {
                                    slot.config.part.clone_from(&destination.config.part);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    scopes
}

pub(super) fn node_directives(node: &ast::Node) -> Vec<ast::DirectiveAttachment> {
    let mut directives = node.directives().collect::<Vec<_>>();
    if let Some(body) = node.body() {
        directives.extend(body.syntax().children().filter_map(|item| {
            ast::DirectiveAttachment::cast(item.clone())
                .or_else(|| ast::Directive::cast(item)?.attachment())
        }));
    }
    directives
}

fn portal_reference(reference: &ast::Ref) -> Option<BuiltinDirective> {
    std::iter::successors(reference.syntax().parent(), |node| node.parent())
        .take_while(|node| node.kind() != K::Node)
        .find_map(|node| ast::DirectiveAttachment::cast(node.clone()))?
        .builtin()
        .filter(|directive| {
            matches!(
                directive,
                BuiltinDirective::Portal | BuiltinDirective::AnchorTo
            )
        })
}

fn lacks_portal_host(node: &ast::Node, callee: Option<Site>, components: &Components) -> bool {
    !has_directive(node, BuiltinDirective::PortalHost)
        && callee.is_none_or(|site| {
            components
                .get(&site)
                .is_some_and(|contract| contract.root_lacks_portal_host)
        })
}

fn check_handles(
    source: Source<'_>,
    components: &Components,
    component: &ast::Component,
    repeated: &[(u32, u32)],
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let mut declarations = BTreeMap::<String, Vec<Option<(u32, u32)>>>::new();
    let mut siblings = BTreeSet::new();
    let mut uses = Vec::new();
    let mut targets = BTreeMap::<String, Vec<ast::Node>>::new();
    for reference in component.syntax().descendants().filter_map(ast::Ref::cast) {
        let Some(name) = reference.name().map(|name| name.text().to_owned()) else {
            continue;
        };
        let range = reference.syntax().range();
        if reference
            .syntax()
            .parent()
            .is_some_and(|parent| matches!(parent.kind(), K::Node | K::SlotHeadArg))
        {
            let scope = repeated
                .iter()
                .copied()
                .filter(|(start, end)| range.start >= *start && range.end <= *end)
                .min_by_key(|(start, end)| end - start);
            let parent = reference.syntax().parent().and_then(|node| node.parent());
            let boundary = std::iter::successors(parent, |node| node.parent())
                .find(|node| matches!(node.kind(), K::Node | K::FillSlot | K::ForNode | K::Slot));
            if !siblings.insert((name.clone(), boundary.map(|node| node.range().start))) {
                source.error(
                    diagnostics,
                    "E202",
                    reference.syntax(),
                    format!("duplicate sibling handle `&{name}`"),
                );
            }
            if let Some(target) = reference
                .syntax()
                .parent()
                .cloned()
                .and_then(ast::Node::cast)
            {
                targets.entry(name.clone()).or_default().push(target);
            }
            declarations.entry(name).or_default().push(scope);
        } else {
            uses.push((name, reference));
        }
    }
    let mut dependencies = BTreeMap::<u32, (SyntaxNode, BTreeSet<u32>)>::new();
    for (name, reference) in uses {
        let range = reference.syntax().range();
        let Some(scopes) = declarations.get(&name) else {
            source.error(
                diagnostics,
                if portal_reference(&reference).is_some() {
                    "E310"
                } else {
                    "E202"
                },
                reference.syntax(),
                format!("unknown NodeRef `&{name}`"),
            );
            continue;
        };
        if !scopes
            .iter()
            .any(|scope| scope.is_none_or(|(start, end)| range.start >= start && range.end <= end))
        {
            source.error(
                diagnostics,
                "E_LOOP_SCOPED_HANDLE",
                reference.syntax(),
                format!("handle `&{name}` is local to a repeated slot or loop"),
            );
            continue;
        }
        let Some(directive) = portal_reference(&reference) else {
            continue;
        };
        let Some([target]) = targets.get(&name).map(Vec::as_slice) else {
            continue;
        };
        if directive == BuiltinDirective::Portal {
            let callee = source.component(target);
            // A slot declaration can also supply this handle.
            if (callee.is_none() || scopes.len() == 1)
                && lacks_portal_host(target, callee, components)
            {
                source.error(
                    diagnostics,
                    "E310",
                    reference.syntax(),
                    "@portal target requires @portal_host",
                );
                continue;
            }
        }
        let Some(portal) = std::iter::successors(reference.syntax().parent(), |node| node.parent())
            .find_map(|node| ast::Node::cast(node.clone()))
        else {
            continue;
        };
        let (_, edges) = dependencies
            .entry(portal.syntax().range().start)
            .or_insert_with(|| (portal.syntax().clone(), BTreeSet::new()));
        edges.extend(
            std::iter::successors(Some(target.syntax()), |node| node.parent())
                .filter_map(|node| ast::Node::cast(node.clone()))
                .filter(|node| {
                    node_directives(node)
                        .iter()
                        .any(|directive| directive.builtin() == Some(BuiltinDirective::Portal))
                })
                .map(|node| node.syntax().range().start),
        );
    }
    let mut done = BTreeSet::new();
    for (&root, (syntax, _)) in &dependencies {
        let mut active = BTreeSet::new();
        let mut pending = vec![(root, false)];
        while let Some((node, leaving)) = pending.pop() {
            if leaving {
                active.remove(&node);
                done.insert(node);
            } else if !done.contains(&node) {
                if !active.insert(node) {
                    source.error(
                        diagnostics,
                        "E310",
                        syntax,
                        "portal host and anchor dependencies form a cycle",
                    );
                    return;
                }
                pending.push((node, true));
                if let Some((_, edges)) = dependencies.get(&node) {
                    pending.extend(edges.iter().map(|&target| (target, false)));
                }
            }
        }
    }
}

fn split_numeric(text: &str) -> Option<(&str, &str)> {
    let unit_start = text
        .find(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | '_'))
        .unwrap_or(text.len());
    Some((text.get(..unit_start)?, text.get(unit_start..)?))
}

pub(super) fn measure(source: Source<'_>, expr: &Expr) -> Option<(f64, &'static str)> {
    // Limit constant expansion even for malformed or highly shared definition graphs.
    measure_expr(source, expr.clone(), &mut 1024, 0)
}

fn measure_expr(
    source: Source<'_>,
    expr: Expr,
    budget: &mut usize,
    depth: usize,
) -> Option<(f64, &'static str)> {
    *budget = budget.checked_sub(1)?;
    if depth >= 64 {
        return None;
    }
    let mut evaluate = |expr: Expr| measure_expr(source, expr, budget, depth + 1);
    let result = match ungroup(expr)? {
        Expr::Literal(value) => {
            let token = value
                .value()
                .filter(|token| token.kind() == K::NumCandidate)?;
            let (number, unit) = split_numeric(token.text())?;
            let number: f64 = number.replace('_', "").parse().ok()?;
            match unit {
                "s" => (number * 1000.0, "ms"),
                "" => (number, ""),
                "ms" => (number, "ms"),
                "dp" => (number, "dp"),
                "px" => (number, "px"),
                "rem" => (number, "rem"),
                "fr" => (number, "fr"),
                "%" => (number, "%"),
                "vw" => (number, "vw"),
                "vh" => (number, "vh"),
                "vmin" => (number, "vmin"),
                "vmax" => (number, "vmax"),
                _ => return None,
            }
        }
        Expr::Name(value) => {
            let (definition_source, definition) = source.resolve(&name(value.name()?))?;
            if !matches!(definition.kind(), K::ConstDecl | K::PureAlias) {
                return None;
            }
            return measure_expr(
                definition_source,
                ast::child(definition)?,
                budget,
                depth + 1,
            );
        }
        Expr::Prefix(value) if value.operator()?.kind() == K::Minus => {
            let (number, unit) = evaluate(value.operand()?)?;
            (-number, unit)
        }
        Expr::Binary(value) => {
            let mut operands = value.operands();
            let (a, ua) = evaluate(operands.next()?)?;
            let (b, ub) = evaluate(operands.next()?)?;
            match value.operator()?.kind() {
                K::Plus | K::Minus
                    if ua == ub || (ua.is_empty() && a == 0.0) || (ub.is_empty() && b == 0.0) =>
                {
                    let unit = if ua.is_empty() { ub } else { ua };
                    (
                        if value.operator()?.kind() == K::Plus {
                            a + b
                        } else {
                            a - b
                        },
                        unit,
                    )
                }
                K::Star if ua.is_empty() => (a * b, ub),
                K::Star if ub.is_empty() => (a * b, ua),
                K::Slash if b != 0.0 && ua == ub => (a / b, ""),
                K::Slash if b != 0.0 && ub.is_empty() => (a / b, ua),
                _ => return None,
            }
        }
        Expr::Call(call) => {
            let function = name(call.name()?);
            if source.resolve(&function).is_some() {
                return None;
            }
            let mut args = call.arguments().filter_map(|arg| arg.value());
            let (a, unit) = evaluate(args.next()?)?;
            match function.as_str() {
                "abs" => (a.abs(), unit),
                "fr" if unit.is_empty() => (a.max(0.0), "fr"),
                "pct" if unit.is_empty() => (a, "%"),
                "ratio" if unit.is_empty() => (a.clamp(0.0, 1.0), ""),
                "min" | "max" | "clamp" => {
                    let (b, other) = evaluate(args.next()?)?;
                    if other != unit {
                        return None;
                    }
                    let number = match function.as_str() {
                        "min" => a.min(b),
                        "max" => a.max(b),
                        _ => {
                            let (c, high_unit) = evaluate(args.next()?)?;
                            if high_unit != unit {
                                return None;
                            }
                            a.max(b.min(c))
                        }
                    };
                    (number, unit)
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    result.0.is_finite().then_some(result)
}

pub(super) fn milliseconds(source: Source<'_>, expression: &Expr) -> Option<f64> {
    let (value, unit) = measure(source, expression)?;
    (unit == "ms" || (unit.is_empty() && value == 0.0)).then_some(value)
}

#[derive(Clone, Copy, Default)]
struct FrameInfo {
    emits: bool,
    caps: u8,
}

type Frames = BTreeMap<Site, FrameInfo>;

fn animatable(property: &str) -> bool {
    matches!(
        property,
        "w" | "h"
            | "size"
            | "len"
            | "aspect_ratio"
            | "bg"
            | "color"
            | "opacity"
            | "outline"
            | "border"
            | "backdrop_blur"
            | "box_shadow"
            | "transform"
            | "x"
            | "y"
            | "rotate"
            | "scale"
            | "scale_x"
            | "scale_y"
            | "pivot"
            | "origin_x"
            | "origin_y"
            | "offset_x"
            | "offset_y"
            | "gap"
            | "pad"
            | "margin"
            | "font_size"
            | "font_weight"
            | "letter_spacing"
            | "line_height"
            | "text_outline"
            | "text_shadow"
    ) || property.starts_with("border_") && property != "border_style"
        || property.starts_with("radius")
        || property.starts_with("pad_")
        || property.starts_with("gap_")
        || property.starts_with("margin_")
}

fn static_emit_arg(source: Source<'_>, expr: Expr) -> bool {
    // Host reads through an alias must fail the same check as direct reads.
    let mut pending = vec![(source, expr.syntax().clone())];
    let mut visited = BTreeSet::new();
    while let Some((source, expression)) = pending.pop() {
        for node in expression.descendants() {
            match node.kind() {
                K::Query | K::Ref => return false,
                K::NameExpr | K::CallExpr => {
                    let Some(n) = ast::child::<ast::Name>(&node).map(name) else {
                        continue;
                    };
                    if matches!(
                        n.as_str(),
                        "t" | "input_prompt" | "is_provided" | "container"
                    ) {
                        return false;
                    }
                    if let Some((origin, definition)) = source.resolve(&n) {
                        match definition.kind() {
                            K::ConstDecl | K::PureAlias => {
                                if visited.insert(origin.at(definition)) {
                                    pending.push((origin, definition.clone()));
                                }
                            }
                            K::Enum => {}
                            _ => return false,
                        }
                    }
                }
                _ => {}
            }
        }
    }
    true
}

fn collect_frames(program: &LinkedProgram, diagnostics: &mut Vec<CompilerDiagnostic>) -> Frames {
    let mut result = Frames::new();
    for (module, linked) in program.modules.iter().enumerate() {
        let source = Source { program, module };
        for item in linked
            .ast
            .items()
            .filter_map(|item| ast::Keyframes::cast(item.syntax().clone()))
        {
            let mut info = FrameInfo::default();
            for frame in item.frames() {
                for property in frame.properties() {
                    let Some(key) = key(property.key()) else {
                        continue;
                    };
                    if !animatable(&key) {
                        source.error(
                            diagnostics,
                            "E212",
                            property.syntax(),
                            format!("`{key}` is not animatable"),
                        );
                    }
                    info.caps |= property_caps(&key, property.value().as_ref());
                }
                for emission in frame.emissions() {
                    info.emits = true;
                    let mod_scope = source.role() == Some(PackageRole::Mod);
                    if mod_scope
                        || emission
                            .action()
                            .map(name)
                            .and_then(|n| source.resolve(&n))
                            .is_none_or(|(_, action)| action.kind() != K::Action)
                        || emission
                            .arguments()
                            .filter_map(|arg| arg.value())
                            .any(|expr| !static_emit_arg(source, expr))
                    {
                        source.error(
                            diagnostics,
                            "E504",
                            emission.syntax(),
                            if mod_scope {
                                "Mod keyframes cannot emit actions"
                            } else {
                                "keyframe emit requires a top-level action and constant arguments"
                            },
                        );
                    }
                }
            }
            result.insert(source.at(item.syntax()), info);
        }
    }
    result
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MotionTiming {
    pub(crate) duration_ms: f32,
    pub(crate) delay_ms: f32,
    pub(crate) iterations: f32,
    pub(crate) exit: bool,
    pub(crate) infinite: bool,
    pub(crate) keep_reduced_motion: bool,
}

pub(crate) fn motion_timing(
    program: &LinkedProgram,
    module: usize,
    directive: &ast::DirectiveAttachment,
) -> Option<MotionTiming> {
    let source = Source { program, module };
    let duration = milliseconds(source, &named_argument(directive, "duration")?)?;
    let delay = match named_argument(directive, "delay") {
        Some(delay) => milliseconds(source, &delay)?,
        None => 0.0,
    };
    let iteration_arg = named_argument(directive, "iterations");
    let infinite = iteration_arg.as_ref().and_then(dot).as_deref() == Some("infinite");
    let iterations = match iteration_arg {
        Some(expr) if !infinite => {
            let (value, unit) = measure(source, &expr)?;
            if !unit.is_empty() {
                return None;
            }
            value
        }
        _ => 1.0,
    };
    let is = |argument, variant| -> Option<bool> {
        match named_argument(directive, argument) {
            Some(expr) => Some(dot(&expr)?.as_str() == variant),
            None => Some(false),
        }
    };
    Some(MotionTiming {
        duration_ms: duration as f32,
        delay_ms: delay as f32,
        iterations: iterations as f32,
        exit: is("phase", "exit")?,
        infinite,
        keep_reduced_motion: is("reduced_motion", "keep")?,
    })
}

fn directive_caps(
    source: Source<'_>,
    directive: &ast::DirectiveAttachment,
    frames: &Frames,
    skin: bool,
    a_mod: bool,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> u8 {
    use BuiltinDirective::{Animation, Material, Transition};
    let kind = directive.builtin();
    if a_mod && matches!(kind, Some(Animation | Transition)) {
        match motion_timing(source.program, source.module, directive) {
            Some(timing)
                if fret_loader::verify_mod_motion_timing(
                    timing.duration_ms,
                    timing.delay_ms,
                    timing.iterations,
                    timing.exit,
                    timing.infinite,
                    timing.keep_reduced_motion,
                )
                .is_ok() => {}
            _ => source.error(
                diagnostics,
                "E613",
                directive.syntax(),
                "Mod motion timing must be static and within the loader limits",
            ),
        }
    }
    match kind {
        Some(Material) => CAP_COMPOSITE,
        Some(Transition) => {
            let prop = named_argument(directive, "prop").as_ref().and_then(dot);
            if prop.as_deref().is_none_or(|p| !animatable(p)) {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "transition requires an animatable property",
                );
            }
            CAP_MOTION | prop.as_deref().map_or(0, |name| property_caps(name, None))
        }
        Some(Animation) => {
            if a_mod && motion_track_name(source.program, source.module, directive).is_none() {
                source.error(
                    diagnostics,
                    "E613",
                    directive.syntax(),
                    "a Mod animation requires a nonempty constant track name",
                );
            }
            let info = named_argument(directive, "frames")
                .as_ref()
                .and_then(expr_name)
                .and_then(|name| source.resolve(&name))
                .and_then(|(origin, node)| frames.get(&origin.at(node)));
            if skin && info.is_some_and(|frame| frame.emits) {
                source.error(
                    diagnostics,
                    "E504",
                    directive.syntax(),
                    "skin or Mod animation cannot reference keyframes that emit actions",
                );
            } else if info.is_none() {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "animation frames must resolve to a keyframes declaration",
                );
            }
            let caps = info.map_or(0, |frame| frame.caps);
            let variant = |name| named_argument(directive, name).as_ref().and_then(dot);
            if named_argument(directive, "restart").is_some()
                && (variant("phase").as_deref() == Some("exit")
                    || variant("iterations").as_deref() == Some("infinite"))
            {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "animation restart requires finite non-exit playback",
                );
            }
            if named_argument(directive, "phase")
                .as_ref()
                .and_then(dot)
                .as_deref()
                == Some("exit")
                && caps & CAP_LAYOUT != 0
            {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "exit animations cannot change layout",
                );
            }
            CAP_MOTION | caps
        }
        _ if skin => {
            source.error(diagnostics, "E505", directive.syntax(), "only transition, animation, and material directives are allowed in static style bodies");
            0
        }
        _ => 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StyleScope {
    Node,
    Skin,
    CallerOverride,
    Mod,
}

fn style_caps(
    source: Source<'_>,
    body: impl IntoIterator<Item = SyntaxNode>,
    frames: &Frames,
    scope: StyleScope,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> u8 {
    let mut caps = 0;
    for item in body {
        match item.kind() {
            K::Property => {
                if let Some(property) = ast::Property::cast(item)
                    && let Some(prop) = key(property.key())
                {
                    let value = property.value();
                    let property_mask = property_caps(&prop, value.as_ref());
                    if matches!(scope, StyleScope::CallerOverride | StyleScope::Mod)
                        && property_mask == 0
                    {
                        source.error(
                            diagnostics,
                            "E412",
                            property.syntax(),
                            format!("`{prop}` is not an overridable style property"),
                        );
                    }
                    if scope == StyleScope::Mod
                        && prop == "cursor"
                        && value.as_ref().and_then(dot).as_deref() == Some("none")
                    {
                        source.error(
                            diagnostics,
                            "E613",
                            property.syntax(),
                            "Mods cannot hide the pointer cursor",
                        );
                    }
                    caps |= property_mask;
                }
            }
            K::Directive => {
                if let Some(directive) = ast::Directive::cast(item).and_then(|d| d.attachment()) {
                    caps |= directive_caps(
                        source,
                        &directive,
                        frames,
                        scope != StyleScope::Node,
                        scope == StyleScope::Mod,
                        diagnostics,
                    );
                }
            }
            K::WhenBlock => {
                caps |= style_caps(source, item.children(), frames, scope, diagnostics);
            }
            _ => {}
        }
    }
    caps
}

fn container_query(node: &SyntaxNode) -> bool {
    node.descendants()
        .filter_map(ast::PostfixField::cast)
        .any(|field| field.receiver().as_ref().and_then(expr_name).as_deref() == Some("container"))
}

pub(crate) fn motion_track_name(
    program: &LinkedProgram,
    module: usize,
    directive: &ast::DirectiveAttachment,
) -> Option<String> {
    match directive.builtin()? {
        BuiltinDirective::Animation => track_name_bound(
            Source { program, module },
            named_argument(directive, "track")?,
            64,
        ),
        BuiltinDirective::Transition => {
            dot(&named_argument(directive, "prop")?).map(|prop| format!(".{prop}"))
        }
        _ => None,
    }
}

fn track_name_bound(source: Source<'_>, expr: Expr, depth: usize) -> Option<String> {
    if let Some(token) = literal(&expr) {
        return fret_syntax::decode_string_literal(token.text()).filter(|name| !name.is_empty());
    }
    let (origin, node) = source.resolve(&expr_name(&expr)?)?;
    if !matches!(node.kind(), K::ConstDecl | K::PureAlias) {
        return None;
    }
    track_name_bound(origin, ast::child(node)?, depth.checked_sub(1)?)
}

fn pseudo_bit(value: &ast::DotEnum) -> Option<u16> {
    let member = value.member()?;
    let bit = PSEUDO_STATES
        .iter()
        .position(|name| *name == member.text())?;
    1u16.checked_shl(u32::try_from(bit).ok()?)
}

fn possible_when(condition: Expr, bucket: u16) -> Option<bool> {
    match ungroup(condition)? {
        Expr::Literal(value) => match value.value()?.text() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        Expr::DotEnum(value) => Some(bucket & pseudo_bit(&value)? != 0),
        Expr::Prefix(value) if value.operator()?.kind() == K::Bang => {
            Some(!possible_when(value.operand()?, bucket)?)
        }
        Expr::Binary(value) => {
            let mut operands = value.operands();
            let left = possible_when(operands.next()?, bucket);
            let right = possible_when(operands.next()?, bucket);
            match value.operator()?.kind() {
                K::And if left == Some(false) || right == Some(false) => Some(false),
                K::Or if left == Some(true) || right == Some(true) => Some(true),
                K::And => Some(left? && right?),
                K::Or => Some(left? || right?),
                K::EqEq => Some(left? == right?),
                K::NotEq => Some(left? != right?),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Peak distinct tracks for a Mod part, saturated at one above the per-part limit.
pub(crate) fn mod_track_peak(program: &LinkedProgram, module: usize, body: &SyntaxNode) -> u8 {
    track_peak(Source { program, module }, body, body.descendants())
}

const MOD_TRACK_LIMIT: u8 = 4;

fn track_peak(
    source: Source<'_>,
    body: &SyntaxNode,
    nodes: impl Iterator<Item = SyntaxNode>,
) -> u8 {
    let mut tracks = BTreeMap::<(bool, String), Vec<Vec<Expr>>>::new();
    for directive in nodes.filter_map(ast::DirectiveAttachment::cast) {
        let Some(name) = motion_track_name(source.program, source.module, &directive) else {
            continue;
        };
        let conditions = std::iter::successors(directive.syntax().parent(), |node| node.parent())
            .take_while(|node| node.range() != body.range())
            .filter_map(|node| ast::WhenBlock::cast(node.clone()))
            .filter_map(|when| when.condition())
            .collect();
        let animation = directive.builtin() == Some(BuiltinDirective::Animation);
        tracks
            .entry((animation, name))
            .or_default()
            .push(conditions);
    }
    let mask = tracks
        .values()
        .flatten()
        .flatten()
        .flat_map(|condition| condition.syntax().descendants())
        .filter_map(ast::DotEnum::cast)
        .filter_map(|value| pseudo_bit(&value))
        .fold(0, |mask, bit| mask | bit);
    let buckets = std::iter::successors(Some(mask), |&bucket| {
        (bucket != 0).then(|| (bucket - 1) & mask)
    });
    let mut peak = 0;
    for bucket in buckets {
        let active = tracks
            .values()
            .filter(|sites| {
                sites.iter().any(|conditions| {
                    conditions
                        .iter()
                        .all(|condition| possible_when(condition.clone(), bucket) != Some(false))
                })
            })
            .take(usize::from(MOD_TRACK_LIMIT) + 1)
            .count();
        peak = peak.max(u8::try_from(active).unwrap_or(MOD_TRACK_LIMIT + 1));
        if peak > MOD_TRACK_LIMIT || active == tracks.len() {
            break;
        }
    }
    peak
}

fn check_track_limit(
    source: Source<'_>,
    body: &SyntaxNode,
    peak: u8,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    if peak > MOD_TRACK_LIMIT {
        source.error(
            diagnostics,
            "E613",
            body,
            "Mod styles allow at most four concurrent motion tracks per part",
        );
    }
}

#[derive(Debug, Default)]
struct Skin {
    root: u8,
    parts: BTreeMap<String, u8>,
}

type Skins = BTreeMap<Site, Skin>;

fn topological(dependencies: &BTreeMap<Site, BTreeSet<Site>>) -> (Vec<Site>, BTreeSet<Site>) {
    let mut remaining = BTreeMap::new();
    let mut reverse = BTreeMap::<Site, Vec<Site>>::new();
    let mut ready = BTreeSet::new();
    for (&site, required) in dependencies {
        remaining.insert(site, required.len());
        if required.is_empty() {
            ready.insert(site);
        }
        for callee in required {
            reverse.entry(*callee).or_default().push(site);
        }
    }
    let mut ordered = Vec::with_capacity(dependencies.len());
    while let Some(site) = ready.pop_first() {
        ordered.push(site);
        remaining.remove(&site);
        for caller in reverse.get(&site).into_iter().flatten() {
            if let Some(count) = remaining.get_mut(caller) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    ready.insert(*caller);
                }
            }
        }
    }
    (ordered, remaining.into_keys().collect())
}

fn source_at(program: &LinkedProgram, (module, _): Site) -> Source<'_> {
    Source { program, module }
}

fn collect_skins(
    program: &LinkedProgram,
    frames: &Frames,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Skins {
    let mut definitions = BTreeMap::new();
    let mut graph = BTreeMap::<Site, BTreeSet<Site>>::new();
    let mut mod_closure = BTreeSet::new();
    let compiling_mod = program
        .packages
        .get(program.root)
        .is_some_and(|pkg| pkg.manifest.role == PackageRole::Mod);
    let mod_modules = program
        .emission_modules()
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    for (module, linked) in program.modules.iter().enumerate() {
        let source = Source { program, module };
        for skin in linked.ast.skins() {
            let site = source.at(skin.syntax());
            let deps = skin
                .body()
                .into_iter()
                .flat_map(|body| body.items().collect::<Vec<_>>())
                .filter_map(|item| ast::SkinSpread::cast(item.syntax().clone()))
                .filter_map(|spread| spread.name().map(name))
                .filter_map(|name| source.resolve(&name))
                .filter(|(_, node)| node.kind() == K::Skin)
                .map(|(origin, node)| origin.at(node))
                .collect();
            graph.insert(site, deps);
            definitions.insert(site, skin);
            if compiling_mod && mod_modules.contains(&module) {
                mod_closure.insert(site);
            }
        }
    }
    let mut work: Vec<_> = mod_closure.iter().copied().collect();
    while let Some(site) = work.pop() {
        for dep in graph.get(&site).into_iter().flatten() {
            if mod_closure.insert(*dep) {
                work.push(*dep);
            }
        }
    }
    let (ordered, cyclic) = topological(&graph);
    for site in cyclic {
        if let Some(skin) = definitions.get(&site) {
            source_at(program, site).error(
                diagnostics,
                "E216",
                skin.syntax(),
                "skin spread graph contains a cycle",
            );
        }
    }
    let mut summaries = Skins::new();
    for site in ordered {
        let source = source_at(program, site);
        let Some(body) = definitions.get(&site).and_then(ast::Skin::body) else {
            continue;
        };
        let is_mod = mod_closure.contains(&site);
        let scope = if is_mod {
            StyleScope::Mod
        } else {
            StyleScope::Skin
        };
        let mut summary = Skin::default();
        for dep in graph.get(&site).into_iter().flatten() {
            if let Some(base) = summaries.get(dep) {
                summary.root |= base.root;
                for (part, &caps) in &base.parts {
                    *summary.parts.entry(part.clone()).or_default() |= caps;
                }
            }
        }
        for part in body
            .items()
            .filter_map(|item| ast::PartSkin::cast(item.syntax().clone()))
        {
            let (Some(name), Some(part_body)) = (key(part.key()), part.body()) else {
                continue;
            };
            let caps = style_caps(
                source,
                part_body.syntax().children(),
                frames,
                scope,
                diagnostics,
            );
            *summary.parts.entry(name).or_default() |= caps;
            if is_mod {
                let body = part_body.syntax();
                let peak = mod_track_peak(source.program, source.module, body);
                check_track_limit(source, body, peak, diagnostics);
            }
        }
        summary.root |= style_caps(source, body.syntax().children(), frames, scope, diagnostics);
        if is_mod {
            // Skin root styles and each part have independent track slots.
            validate_root_tracks(source, body.syntax(), diagnostics);
        }
        summaries.insert(site, summary);
    }
    summaries
}

fn validate_root_tracks(
    source: Source<'_>,
    body: &SyntaxNode,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let peak = track_peak(
        source,
        body,
        body.descendants().filter(|node| {
            !std::iter::successors(node.parent(), |parent| parent.parent())
                .take_while(|parent| parent.range() != body.range())
                .any(|parent| parent.kind() == K::PartSkin)
        }),
    );
    check_track_limit(source, body, peak, diagnostics);
}

fn attached_skins<'a>(source: Source<'_>, node: &ast::Node, skins: &'a Skins) -> Vec<&'a Skin> {
    let mut pending: Vec<_> = actual(node, "skin").into_iter().collect();
    let mut found = Vec::new();
    while let Some(expr) = pending.pop().and_then(ungroup) {
        let symbol = match expr {
            Expr::Name(value) => value.name(),
            Expr::Call(value) => value.name(),
            Expr::List(list) => {
                for item in list.items() {
                    match item {
                        ast::ListItem::Value(item) => pending.push(item),
                        ast::ListItem::Spread(item) => pending.extend(item.value()),
                    }
                }
                None
            }
            Expr::Ternary(value) => {
                pending.extend(value.operands().skip(1));
                None
            }
            Expr::Match(value) => {
                pending.extend(value.arms().filter_map(|arm| arm.value()));
                None
            }
            Expr::Binary(value) if value.operator().is_some_and(|op| op.kind() == K::Coalesce) => {
                pending.extend(value.operands());
                None
            }
            _ => None,
        };
        if let Some(skin) = symbol
            .map(name)
            .and_then(|name| source.resolve(&name))
            .and_then(|(origin, node)| skins.get(&origin.at(node)))
        {
            found.push(skin);
        }
    }
    found
}

fn ancestor_part_caps(
    source: Source<'_>,
    site: &SyntaxNode,
    name: &str,
    skins: &Skins,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> u8 {
    let mut hosts = 0;
    let mut caps = 0;
    for parent in parent_nodes(site) {
        let mut defines_part = false;
        for skin in attached_skins(source, &parent, skins) {
            if let Some(&used) = skin.parts.get(name) {
                defines_part = true;
                caps |= used;
            }
        }
        hosts += usize::from(defines_part);
    }
    if hosts > 1 {
        source.error(
            diagnostics,
            "E416",
            site,
            format!("part `{name}` is styled by overlapping ancestor skin hosts"),
        );
    }
    caps
}

struct ComponentCheck<'a, 's> {
    source: Source<'a>,
    components: &'s Components,
    frames: &'s Frames,
    skins: &'s Skins,
    diagnostics: &'s mut Vec<CompilerDiagnostic>,
}

impl ComponentCheck<'_, '_> {
    fn forwarded(
        &mut self,
        node: &SyntaxNode,
        callee: Option<&Component>,
        part: &str,
        requested: Option<u8>,
    ) -> Option<u8> {
        let Some(&inner) = callee.and_then(|callee| callee.parts.get(part)) else {
            self.source.error(
                self.diagnostics,
                "E412",
                node,
                format!("forwarding requires a child component export part `{part}`"),
            );
            return None;
        };
        let requested = requested.unwrap_or(inner);
        subset(self.source, self.diagnostics, node, requested, inner);
        Some(requested)
    }

    fn parts(
        &mut self,
        node: &ast::Node,
        callee: Option<&Component>,
        exported: &mut BTreeMap<String, u8>,
    ) {
        for part in node.parts() {
            let Some(name) = key(part.name()) else {
                continue;
            };
            let ancestor_caps = ancestor_part_caps(
                self.source,
                node.syntax(),
                &name,
                self.skins,
                self.diagnostics,
            );
            let requested = part
                .capabilities()
                .map(|args| capabilities(self.source, args, self.diagnostics));
            let caps = if let Some(inner) = key(part.inner_part()) {
                let Some(caps) = self.forwarded(part.syntax(), callee, &inner, requested) else {
                    continue;
                };
                subset(
                    self.source,
                    self.diagnostics,
                    part.syntax(),
                    ancestor_caps,
                    caps,
                );
                caps
            } else if let Some(callee) = callee {
                let caps = requested.or(callee.root_caps).unwrap_or(NATIVE_PART_CAPS);
                root_style(
                    self.source,
                    node,
                    callee,
                    caps | ancestor_caps,
                    self.diagnostics,
                );
                caps
            } else {
                requested.unwrap_or(NATIVE_PART_CAPS)
            };
            if part.is_exported() {
                self.record_part(part.syntax(), exported, name, caps);
            }
        }
        for part in node
            .items()
            .filter_map(|item| ast::ExportPart::cast(item.syntax().clone()))
        {
            let (Some(name), Some(inner)) = (key(part.name()), key(part.inner_part())) else {
                continue;
            };
            let requested = part
                .capabilities()
                .map(|args| capabilities(self.source, args, self.diagnostics));
            if let Some(caps) = self.forwarded(part.syntax(), callee, &inner, requested) {
                let ancestor_caps = ancestor_part_caps(
                    self.source,
                    node.syntax(),
                    &name,
                    self.skins,
                    self.diagnostics,
                );
                subset(
                    self.source,
                    self.diagnostics,
                    part.syntax(),
                    ancestor_caps,
                    caps,
                );
                self.record_part(part.syntax(), exported, name, caps);
            }
        }
    }

    fn record_part(
        &mut self,
        site: &SyntaxNode,
        parts: &mut BTreeMap<String, u8>,
        name: String,
        caps: u8,
    ) {
        let original = parts.entry(name.clone()).or_insert(caps);
        if *original != caps {
            self.source.error(
                self.diagnostics,
                "E417",
                site,
                format!("export part `{name}` must declare the same capabilities at every site"),
            );
        }
    }

    fn call_style(&mut self, node: &ast::Node, callee: Option<&Component>) {
        let mut caps = 0;
        let mut styles_root = false;
        if let Some(callee) = callee {
            for arg in node.actuals().iter().flat_map(ast::Actuals::arguments) {
                let Some(property) = key(arg.key()) else {
                    continue;
                };
                if callee.params.contains_key(&property) {
                    continue;
                }
                let mask = if property == "skin" {
                    styles_root = true;
                    attached_skins(self.source, node, self.skins)
                        .iter()
                        .fold(0, |caps, skin| caps | skin.root)
                } else {
                    property_caps(&property, actual_value(&arg).as_ref())
                };
                styles_root |= mask != 0;
                caps |= mask;
            }
        }
        for directive in directives(node) {
            let mask = directive_caps(
                self.source,
                &directive,
                self.frames,
                false,
                false,
                self.diagnostics,
            );
            styles_root |= mask != 0;
            caps |= mask;
        }
        for item in node.items() {
            if let Some(when) = ast::WhenBlock::cast(item.syntax().clone()) {
                styles_root = true;
                caps |= style_caps(
                    self.source,
                    when.syntax().children(),
                    self.frames,
                    StyleScope::Node,
                    self.diagnostics,
                );
            }
            if let Some(override_part) = ast::OverridePart::cast(item.syntax().clone()) {
                let (Some(name), Some(body)) = (key(override_part.name()), override_part.body())
                else {
                    continue;
                };
                let requested = style_caps(
                    self.source,
                    body.syntax().children(),
                    self.frames,
                    StyleScope::CallerOverride,
                    self.diagnostics,
                );
                if let Some(&granted) = callee.and_then(|callee| callee.parts.get(&name)) {
                    subset(
                        self.source,
                        self.diagnostics,
                        body.syntax(),
                        requested,
                        granted,
                    );
                } else {
                    self.source.error(
                        self.diagnostics,
                        "E412",
                        body.syntax(),
                        format!("caller override requires a child component export part `{name}`"),
                    );
                }
                if container_query(body.syntax()) {
                    self.source.error(
                        self.diagnostics,
                        "E412",
                        body.syntax(),
                        "caller overrides cannot query a container across the component boundary",
                    );
                }
            }
        }
        if let Some(callee) = callee {
            if styles_root {
                root_style(self.source, node, callee, caps, self.diagnostics);
            } else if callee.roots != Cardinality::ONE
                && (directives(node).next().is_some()
                    || node
                        .items()
                        .any(|item| item.syntax().kind() == K::CommandContext))
            {
                self.source.error(
                    self.diagnostics,
                    "E412",
                    node.syntax(),
                    "caller node attachments require a single-root component",
                );
            }
        }
    }

    fn verify_root(
        &mut self,
        component: &ast::Component,
        body: &SyntaxNode,
        declares_root: bool,
        cardinality: Cardinality,
    ) -> Option<ast::Node> {
        let mut roots = body.children().filter(flow_item);
        let root = roots
            .next()
            .and_then(ast::Node::cast)
            .filter(|_| roots.next().is_none() && cardinality == Cardinality::ONE);
        let requires_root = declares_root || component.wraps().is_some();
        if requires_root && root.is_none() {
            self.source.error(
                self.diagnostics,
                "E411",
                body,
                "wraps and ...root: Props require a single root node",
            );
        }
        let mut spreads = body.descendants().filter_map(ast::RootSpread::cast);
        let Some(first) = spreads.next() else {
            if declares_root && root.is_some() {
                self.source.error(
                    self.diagnostics,
                    "E_UNUSED_ROOT_SPREAD",
                    body,
                    "the declared ...root must be spread on the root node",
                );
                return None;
            }
            return root;
        };
        let mut valid = root.is_some();
        for (index, spread) in std::iter::once(first).chain(spreads).enumerate() {
            let enclosing = spread.syntax().parent().and_then(SyntaxNode::parent);
            let on_root = enclosing
                .zip(root.as_ref())
                .is_some_and(|(node, root)| node.range() == root.syntax().range());
            let error = if !declares_root {
                "...root requires a declared ...root: Props parameter"
            } else if root.is_none() {
                continue;
            } else if !on_root {
                "...root can only be spread on the root node"
            } else if index != 0 {
                "...root can only be spread once"
            } else {
                continue;
            };
            valid = false;
            self.source
                .error(self.diagnostics, "E411", spread.syntax(), error);
        }
        root.filter(|_| valid)
    }

    fn run(
        &mut self,
        component: &ast::Component,
        repeated_regions: &mut Vec<(u32, u32)>,
    ) -> Option<Component> {
        let body = component.body()?;
        let mut params = BTreeMap::new();
        let mut channels = BTreeMap::new();
        let mut root_caps = None;
        for parameter in component
            .parameters()
            .into_iter()
            .flat_map(|params| params.parameters().collect::<Vec<_>>())
        {
            let mode = parameter.mode();
            if let Some(value) = parameter.root_capabilities() {
                root_caps = Some(capabilities(self.source, value, self.diagnostics));
            }
            if mode == ParamMode::RequiredInout && parameter.default_value().is_some() {
                self.source.error(
                    self.diagnostics,
                    "E414",
                    parameter.syntax(),
                    "inout! cannot declare a default",
                );
            }
            if let Some(name) = parameter.name().map(name) {
                params.insert(name.clone(), mode);
                channels.insert(
                    name,
                    match mode {
                        ParamMode::RequiredInout => Channel::Writable,
                        ParamMode::Inout => Channel::MaybeWritable,
                        _ => Channel::Value,
                    },
                );
            }
        }
        for item in component.items() {
            match item.syntax().kind() {
                K::State | K::Computed | K::Out => {
                    if let Some(name) = ast::child::<ast::Name>(item.syntax()).map(name) {
                        channels.insert(
                            name,
                            if item.syntax().kind() == K::State {
                                Channel::Writable
                            } else {
                                Channel::Value
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        Channels {
            source: self.source,
            components: self.components,
            diagnostics: self.diagnostics,
            scopes: vec![channels],
        }
        .block(body.syntax(), []);

        let mut slots = collect_slots(self.source, component, body.syntax(), self.diagnostics);
        let repeated = repeated_fills(self.source, self.components, component, &mut slots);
        check_handles(
            self.source,
            self.components,
            component,
            &repeated,
            self.diagnostics,
        );
        repeated_regions.extend(repeated);
        for declaration in body.syntax().descendants().filter_map(ast::Slot::cast) {
            let id = key(declaration.key()).unwrap_or_default();
            let part = slots.get(&id).and_then(|slot| slot.config.part.as_deref());
            if let Some(part) = part {
                let caps = ancestor_part_caps(
                    self.source,
                    declaration.syntax(),
                    part,
                    self.skins,
                    self.diagnostics,
                );
                if let Some(contract) = slots.get_mut(&id) {
                    contract.part_caps |= caps;
                }
            }
        }
        let flow = Flow {
            source: self.source,
            components: self.components,
            slots: &slots,
        };
        let mut fallbacks = BTreeMap::<String, Cardinality>::new();
        for declaration in body.syntax().descendants().filter_map(ast::Slot::cast) {
            let name = key(declaration.key()).unwrap_or_default();
            let count = declaration
                .body()
                .map_or(Cardinality::ZERO, |body| flow.one(body.syntax()));
            if let Some(fallback) = declaration.body()
                && let Some(slot) = slots.get(&name)
            {
                check_slot_root(
                    &flow,
                    slot,
                    fallback.syntax(),
                    &fallback.syntax().children().collect::<Vec<_>>(),
                    self.diagnostics,
                );
            }
            fallbacks
                .entry(name)
                .and_modify(|existing| *existing = existing.either(count))
                .or_insert(count);
        }

        let roots = flow.one(body.syntax());
        let verified_root = self.verify_root(component, body.syntax(), root_caps.is_some(), roots);
        let root_callee = verified_root
            .as_ref()
            .and_then(|root| self.source.component(root));
        if let Some(caps) = root_caps
            && let Some(root) = &verified_root
            && let Some(callee) = root_callee.and_then(|site| self.components.get(&site))
        {
            root_style(self.source, root, callee, caps, self.diagnostics);
        }
        // Callee contracts are available in dependency order, using each root's lexical module.
        let root_lacks_portal_host = verified_root
            .as_ref()
            .is_some_and(|root| lacks_portal_host(root, root_callee, self.components));
        let mut flow_items = body.syntax().children().filter(flow_item);
        let root_slot = flow_items
            .next()
            .and_then(ast::Slot::cast)
            .filter(|_| flow_items.next().is_none())
            .map(|slot| key(slot.key()).unwrap_or_default());
        let mut parts = BTreeMap::new();
        for node in body.syntax().descendants().filter_map(ast::Node::cast) {
            if node.name().map(name).as_deref() == Some("frame")
                && let Some(body) = node.body()
                && flow.one(body.syntax()).max > 1
            {
                self.source.error(
                    self.diagnostics,
                    "E301",
                    body.syntax(),
                    "frame accepts at most one flow child",
                );
            }
            let callee = self
                .source
                .component(&node)
                .and_then(|site| self.components.get(&site));
            self.parts(&node, callee, &mut parts);
            self.call_style(&node, callee);
            if let Some(callee) = callee {
                check_fills(&flow, &node, callee, self.diagnostics);
            }
        }
        for (name, fallback) in fallbacks {
            if let Some(slot) = slots.get_mut(&name) {
                slot.fallback = fallback;
            }
        }
        Some(Component {
            params,
            root_caps,
            verified_root: verified_root.map(|node| node.syntax().range().start),
            root_lacks_portal_host,
            slots,
            parts,
            roots,
            root_slot,
        })
    }
}

fn public_components(
    program: &LinkedProgram,
    modules: impl IntoIterator<Item = usize>,
    selectable_entry: Option<usize>,
) -> BTreeMap<String, Site> {
    let mut exports = BTreeMap::new();
    for module in modules {
        let Some(linked) = program.modules.get(module) else {
            continue;
        };
        let source = Source { program, module };
        for item in linked.ast.items() {
            let public = item
                .visibility()
                .is_some_and(|visibility| !visibility.is_package());
            if let Some(component) = ast::Component::cast(item.syntax().clone()) {
                if (public || selectable_entry == Some(module))
                    && let Some(name) = component.name().map(name)
                {
                    exports.insert(name, source.at(component.syntax()));
                }
            } else if public {
                let selection = ast::Import::cast(item.syntax().clone())
                    .and_then(|item| item.selection())
                    .or_else(|| {
                        ast::Reexport::cast(item.syntax().clone()).and_then(|item| item.selection())
                    });
                if let Some(selection) = selection {
                    for symbol in selection
                        .items()
                        .filter_map(|symbol| symbol.alias().or_else(|| symbol.name()))
                        .map(name)
                    {
                        if let Some((origin, node)) = source.resolve(&symbol)
                            && node.kind() == K::Component
                        {
                            exports.insert(symbol, origin.at(node));
                        }
                    }
                }
            }
        }
    }
    exports
}

fn check_overrides(
    program: &LinkedProgram,
    components: &Components,
    frames: &Frames,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Vec<Override> {
    let mut overrides = Vec::new();
    let mut targets = BTreeSet::new();
    let Some(root) = program.packages.get(program.root) else {
        return overrides;
    };
    if root.manifest.role != PackageRole::Mod {
        return overrides;
    }
    let host = root.target.map(|host| {
        public_components(
            program,
            program
                .modules
                .iter()
                .enumerate()
                .filter_map(|(index, module)| (module.package == host).then_some(index)),
            None,
        )
    });
    for (module, linked) in program
        .modules
        .iter()
        .enumerate()
        .filter(|(_, module)| module.package == program.root)
    {
        let source = Source { program, module };
        for patch in linked.ast.mod_overrides() {
            let (Some(target), Some(body)) = (patch.component().map(name), patch.body()) else {
                continue;
            };
            let mut resolved = None;
            if let Some(host) = &host {
                resolved = program
                    .resolve_mod_component(module, &target)
                    .and_then(|symbol| {
                        let site = (symbol.module, symbol.node.range().start);
                        let canonical = ast::Component::cast(symbol.node.clone())?
                            .name()
                            .map(name)?;
                        let public_name = host
                            .get(&target)
                            .filter(|&&listed| listed == site)
                            .map_or(canonical, |_| target.clone());
                        Some((public_name, site))
                    });
                if resolved.is_none() {
                    source.error(
                        diagnostics,
                        "E412",
                        patch.syntax(),
                        format!(
                            "Mod target `{target}` is not a public component of the host package"
                        ),
                    );
                }
            }
            for part in body.parts() {
                let (Some(part_name), Some(body)) = (key(part.key()), part.body()) else {
                    continue;
                };
                let caps = style_caps(
                    source,
                    body.syntax().children(),
                    frames,
                    StyleScope::Mod,
                    diagnostics,
                );
                let peak = mod_track_peak(program, module, body.syntax());
                check_track_limit(source, body.syntax(), peak, diagnostics);
                subset(source, diagnostics, body.syntax(), caps, MOD_CAPS);
                if container_query(body.syntax()) {
                    source.error(
                        diagnostics,
                        "E412",
                        body.syntax(),
                        "Mod overrides cannot query a container across the host boundary",
                    );
                }
                let component = if let Some((public_name, site)) = &resolved {
                    let Some(&granted) = components
                        .get(site)
                        .and_then(|component| component.parts.get(&part_name))
                    else {
                        source.error(
                            diagnostics,
                            "E412",
                            part.syntax(),
                            format!(
                                "host component `{public_name}` has no export part `{part_name}`"
                            ),
                        );
                        continue;
                    };
                    subset(source, diagnostics, body.syntax(), caps, granted);
                    public_name.clone()
                } else if host.is_none() {
                    target.clone()
                } else {
                    continue;
                };
                if !targets.insert((component.clone(), part_name.clone())) {
                    source.error(
                        diagnostics,
                        "E412",
                        part.syntax(),
                        format!("duplicate Mod override for `{component}.{part_name}`"),
                    );
                    continue;
                }
                overrides.push(Override {
                    module,
                    component,
                    part: part_name,
                    caps,
                    body: body.syntax().clone(),
                });
            }
        }
    }
    overrides
}

pub(crate) fn check_structure(
    program: &LinkedProgram,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Structure {
    let frames = collect_frames(program, diagnostics);
    let skins = collect_skins(program, &frames, diagnostics);
    let mut definitions = BTreeMap::new();
    let mut graph = BTreeMap::new();
    for (module, linked) in program.modules.iter().enumerate() {
        let source = Source { program, module };
        for component in linked.ast.components() {
            let site = source.at(component.syntax());
            let deps = component
                .syntax()
                .descendants()
                .filter_map(ast::Node::cast)
                .filter_map(|node| source.component(&node))
                .collect();
            graph.insert(site, deps);
            definitions.insert(site, component);
        }
    }
    let (ordered, cyclic) = topological(&graph);
    for site in cyclic {
        if let Some(component) = definitions.get(&site) {
            source_at(program, site).error(
                diagnostics,
                "E216",
                component.syntax(),
                "component call graph contains a cycle",
            );
        }
    }
    let mut components = Components::new();
    let mut repeated = BTreeMap::<usize, Vec<(u32, u32)>>::new();
    for &site in &ordered {
        let Some(component) = definitions.get(&site) else {
            continue;
        };
        let mut check = ComponentCheck {
            source: source_at(program, site),
            components: &components,
            frames: &frames,
            skins: &skins,
            diagnostics,
        };
        if let Some(contract) = check.run(component, repeated.entry(site.0).or_default()) {
            components.insert(site, contract);
        }
    }
    let mut export_parts = BTreeMap::new();
    let mut entries = BTreeMap::<_, Vec<_>>::new();
    let mut row_template_entries = BTreeMap::<Site, Vec<String>>::new();
    let mut row_templates = Vec::new();
    let mut internal_row_entries = BTreeSet::new();
    let mut row_template_targets = BTreeSet::new();
    if let Some(package) = program
        .packages
        .get(program.root)
        .filter(|package| package.manifest.role == PackageRole::App)
    {
        for (name, site) in public_components(program, package.entry, package.entry) {
            entries.entry(site).or_default().push(name);
        }
        for (name, site) in public_components(
            program,
            program.emission_modules().iter().copied(),
            package.entry,
        ) {
            if let Some(component) = components.get(&site) {
                for (part, &caps) in &component.parts {
                    export_parts.insert((name.clone(), part.clone()), caps);
                }
            }
        }
        let mut used_entry_names: BTreeSet<String> = entries
            .values()
            .flat_map(|names| names.iter().cloned())
            .collect();
        let mut seen_refs = BTreeSet::new();
        for &module in program.emission_modules() {
            let Some(linked) = program.modules.get(module) else {
                continue;
            };
            let source = Source { program, module };
            let mut refs = Vec::new();
            for node in linked.ast.syntax().descendants() {
                let expr = match node.kind() {
                    K::Actual => ast::Actual::cast(node)
                        .filter(|arg| key(arg.key()).as_deref() == Some("row_template"))
                        .and_then(|arg| actual_value(&arg)),
                    K::Property => ast::Property::cast(node)
                        .filter(|prop| key(prop.key()).as_deref() == Some("row_template"))
                        .and_then(|prop| prop.value()),
                    K::Param => ast::Param::cast(node)
                        .filter(|param| param.name().map(name).as_deref() == Some("row_template"))
                        .and_then(|param| param.default_value()),
                    _ => None,
                };
                if let Some(expr) = expr {
                    for sub in expr.syntax().descendants().filter_map(Expr::cast) {
                        if let Some(token) =
                            literal(&sub).filter(|t| matches!(t.kind(), K::String | K::Raw))
                            && let Some(text) = fret_syntax::decode_string_literal(token.text())
                            && !text.is_empty()
                        {
                            refs.push(text);
                        }
                    }
                }
            }
            for authored in refs {
                if !seen_refs.insert((module, authored.clone())) {
                    continue;
                }
                let Some((origin, target)) = source.resolve(&authored) else {
                    continue;
                };
                if target.kind() != K::Component {
                    continue;
                }
                let Some(component) = ast::Component::cast(target.clone()) else {
                    continue;
                };
                if component.type_params().is_some() {
                    continue;
                }
                let target_site = origin.at(target);
                row_template_targets.insert(target_site);
                let rom_entry = if let Some(existing) =
                    entries.get(&target_site).and_then(|names| names.first())
                {
                    existing.clone()
                } else if let Some(existing) = row_template_entries
                    .get(&target_site)
                    .and_then(|names| names.first())
                {
                    existing.clone()
                } else {
                    let comp_name = component
                        .name()
                        .map(name)
                        .unwrap_or_else(|| authored.clone());
                    let preferred =
                        if Some(module) == package.entry && !used_entry_names.contains(&authored) {
                            authored.clone()
                        } else if let Some(entry_mod) = package.entry
                            && let Some(alias) = program.namespace_alias(entry_mod, origin.module)
                            && !used_entry_names.contains(&format!("{alias}::{comp_name}"))
                        {
                            format!("{alias}::{comp_name}")
                        } else {
                            let pkg = program
                                .modules
                                .get(origin.module)
                                .and_then(|m| program.packages.get(m.package))
                                .map_or("module", |p| p.manifest.name.as_str());
                            let base = format!("{pkg}::{comp_name}");
                            if !used_entry_names.contains(&base) {
                                base
                            } else {
                                format!("{base}@{}", origin.module)
                            }
                        };
                    used_entry_names.insert(preferred.clone());
                    internal_row_entries.insert(preferred.clone());
                    row_template_entries
                        .entry(target_site)
                        .or_default()
                        .push(preferred.clone());
                    preferred
                };
                row_templates.push((module, authored, rom_entry));
            }
        }
    }
    lints::check_source_lints(program, &repeated, diagnostics);
    let overrides = check_overrides(program, &components, &frames, diagnostics);
    let mut verified_roots = BTreeMap::new();
    let mut delegated = BTreeSet::new();
    let mut standalone = row_template_targets;
    // Find helpers whose only use is as another component's controller root.
    // The controller itself is resolved while checking each call.
    for &site in ordered.iter().rev() {
        let Some(component) = definitions.get(&site) else {
            continue;
        };
        let wraps = component.wraps().is_some();
        let is_delegated = delegated.contains(&site);
        let is_standalone = wraps
            || !is_delegated
            || standalone.contains(&site)
            || component
                .visibility()
                .is_some_and(|visibility| !visibility.is_package());
        if is_standalone {
            standalone.insert(site);
        }
        let root = components
            .get(&site)
            .and_then(|contract| contract.verified_root);
        let source = source_at(program, site);
        for node in component.syntax().descendants().filter_map(ast::Node::cast) {
            let callee = source.component(&node);
            if Some(node.syntax().range().start) == root {
                if let Some(callee) = callee {
                    if wraps || is_delegated {
                        delegated.insert(callee);
                    }
                    if is_standalone && !wraps {
                        standalone.insert(callee);
                    }
                }
                verified_roots.insert(site, node);
            } else if let Some(callee) = callee {
                standalone.insert(callee);
            }
        }
    }
    Structure {
        entries,
        row_template_entries,
        row_templates,
        internal_row_entries,
        export_parts,
        overrides,
        verified_roots,
        delegated_only: delegated.difference(&standalone).copied().collect(),
        component_order: ordered,
    }
}
