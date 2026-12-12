//! Structural checks shared by component calls, static skins, and the Mod ABI.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use fret_syntax::ast::{self, AstNode, Expr, ParamMode};
use fret_syntax::{BuiltinDirective, SyntaxKind as K, SyntaxNode};

use crate::linker::LinkedProgram;
use crate::{CompilerDiagnostic, PackageRole};

mod channels;
mod handles;
#[path = "lints.rs"]
mod lints;
use handles::{check_handles, lacks_portal_host};
mod motion;
mod slots;

pub(super) use channels::place_name;
use channels::{Channel, Channels};

pub(super) use slots::parent_nodes;
use slots::{Flow, Slots, check_fills, check_slot_root, collect_slots, repeated_fills, root_style};

use motion::{
    Frames, check_track_limit, collect_frames, directive_caps, split_numeric, track_peak,
};
pub(super) use motion::{measure, milliseconds};
pub(crate) use motion::{mod_track_peak, motion_timing, motion_track_name};

use fret_loader::schema::{BuiltinProp, MOD_ALLOWED_CAPS as MOD_CAPS};
pub(crate) use fret_loader::schema::{
    CAP_A11Y, CAP_COMPOSITE, CAP_HIT, CAP_LAYOUT, CAP_MOTION, CAP_PAINT, CAP_TRANSFORM,
    CAP_TYPOGRAPHY,
};

const NATIVE_PART_CAPS: u8 = CAP_PAINT | CAP_TYPOGRAPHY | CAP_MOTION;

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
    let prop = BuiltinProp::from_name(property);
    let caps = prop.map_or(0, BuiltinProp::mod_caps);
    if matches!(
        prop,
        Some(
            BuiltinProp::Border
                | BuiltinProp::BorderStart
                | BuiltinProp::BorderEnd
                | BuiltinProp::BorderTop
                | BuiltinProp::BorderBottom
        )
    ) && let Some(Expr::Record(record)) = expression.cloned().and_then(ungroup)
    {
        record.items().fold(0, |mask, field| {
            mask | match field {
                ast::RecordEntry::Field(field) => match key(field.key()).as_deref() {
                    Some("color" | "style") => CAP_PAINT,
                    Some("width") => CAP_LAYOUT,
                    _ => caps,
                },
                ast::RecordEntry::Spread(_) => caps,
            }
        })
    } else {
        caps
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
