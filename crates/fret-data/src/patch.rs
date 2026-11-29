//! Compiles declarative UI and reconciles edits against the live tree.
//!
//! Style blocks accept `transition bg "180ms" ease-out` and `animation pulse "1s" linear`.
//! Timeline blocks use `keyframes pulse { at 0.0 { opacity 0; }; }`. Cues can be declared in
//! styles or inline with `cue-click="audio/click.ogg" haptic=light`. `#null` clears a cue or animation.

use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, PropExpr, SourceSpan as Span,
    SpanCheck, UiBlueprint, commit_policy, edges, fail, invalid, literal_string, namespace_segment,
    path_head, typed_property, use_argument,
};
use crate::expr::CompiledExpr as Expr;
use crate::macros::{accessors, data_records};
use crate::motion::{self, Effect, Effects, Keyframes, TRANSFORM_PROPERTIES};
use crate::sandbox::{Checked, Sandbox, SandboxLimit, ValidationIssue, ValidationKind};
use crate::store::{Computed, DataStore, Extern, FlushStats, StoreId, next_id};
use crate::value::{
    MountId, PathId, PathInterner, PathOrigin, PathPrivacy, UiValue, ValueKey, ValueKind,
    is_system_token, token_path,
};
use PropExpr::{Asset, Compiled, Literal, Token};
use UiValue::{Bool, F64, I64, List, Null, Object, Str};
use fret_core::text::{TextDirection, TextStyle};
use fret_core::{ActionId, NodeId, NodeKind, NodeStyle, PseudoState, TreeId, UiTree, WriteBinding};
use fret_core::{
    behaviors::MotionProperty,
    layout::{Overflow, ViewportMetrics},
    semantics::SemanticsFlags,
};
use fret_render::UvRect;
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::{SmallVec, smallvec};
use smol_str::{SmolStr, format_smolstr};
use std::{cell::RefCell, rc::Rc, sync::Arc};

type ThemeStack = SmallVec<[SmolStr; 4]>;
type Specificity = (bool, usize, usize, bool, u32);
type Locals = SmallVec<[SmolStr; 4]>;
type TagSpec = Option<CustomTagSpec>;

data_records! { [] struct Selector {
    tag: SmolStr, parts: Vec<(bool, SmolStr)>, states: PseudoState, specificity: Specificity,
} }
impl Selector {
    fn from_text(selector: &str) -> Option<Self> {
        let mut terms = selector.split(':');
        let base = terms.next()?;
        let mut states = PseudoState::empty();
        for name in terms {
            states |= match name {
                "hover" => PseudoState::HOVERED,
                "active" => PseudoState::ACTIVE,
                "focus" => PseudoState::FOCUSED,
                "focus-visible" => PseudoState::FOCUS_VISIBLE,
                "disabled" => PseudoState::DISABLED,
                "drag-over" => PseudoState::DRAG_OVER,
                "checked" => PseudoState::CHECKED,
                "selected" => PseudoState::SELECTED,
                _ => return None,
            };
        }
        let mut names = base.split(['.', '#']);
        let tag = names.next()?;
        let tag = if tag == "*" { "" } else { tag };
        (!selector.is_empty() && (tag.is_empty() || namespace_segment(tag))).then_some(())?;
        let markers = base.matches(['.', '#']);
        let parts: Vec<_> = markers
            .zip(names)
            .map(|(marker, name)| {
                namespace_segment(name).then(|| (marker == "#", SmolStr::new(name)))
            })
            .collect::<Option<_>>()?;
        let ids = parts.iter().filter(|(id, _)| *id).count();
        Some(Self {
            specificity: (
                !states.is_empty(),
                ids,
                parts.len() - ids,
                !tag.is_empty(),
                states.bits().count_ones(),
            ),
            tag: tag.into(),
            parts,
            states,
        })
    }
    accessors! {
        fn matches(&self, tag: &str, classes: &str, id: Option<&str>) -> bool = (self.tag.is_empty() || self.tag == tag)
            && self.parts.iter().all(|(is_id, name)| {
                if *is_id { id == Some(name) } else { classes.split_whitespace().any(|class| name == class) }
            });
    }
}

data_records! {
    [] struct Rule {
        selector: Selector, namespace: SmolStr, properties: Vec<(Node, Option<Effect>)>,
    }
    [Default] struct Theme { rules: Vec<Rule>, tokens: FxHashMap<SmolStr, Entry>, }
}
impl Theme {
    fn add(&mut self, source: &UiBlueprint, node: Node, keyframes: &Keyframes) -> Result<()> {
        if node.tag != "style" {
            return self.add_token(source, &node);
        }
        let name = node.name()?;
        let selector = Selector::from_text(name)
            .ok_or_else(|| invalid(node.span, format!("invalid style selector `{name}`")))?;
        let properties = node.children.into_iter().map(|node| {
            let effect = Effect::style(&node, source, keyframes)?;
            if effect.is_none() {
                node.require_arg(0)?;
            }
            Ok((node, effect))
        });
        self.rules.push(Rule {
            selector,
            namespace: source.namespace(node.span.file_id).into(),
            properties: properties.collect::<Result<_>>()?,
        });
        Ok(())
    }
    fn add_token(&mut self, source: &UiBlueprint, node: &Node) -> Result<()> {
        if node.tag == "tokens" {
            return node
                .children
                .iter()
                .try_for_each(|n| self.add_token(source, n));
        }
        let entry = node.require_arg(0)?;
        let tag = node.tag.strip_prefix('$').unwrap_or(&node.tag);
        let name = format_smolstr!("${tag}");
        node.span
            .ensure(!is_system_token(&name), "system tokens are read-only")?;
        let name = source.canonical_token(node.span.file_id, &name);
        self.tokens.insert(name.into(), entry.clone());
        Ok(())
    }
    accessors! {
        fn token_entries(&self) -> impl Iterator<Item = (&str, &Entry)> = self.tokens.iter().map(|(name, entry)| (name.as_str(), entry));
    }
}
data_records! {
    [Default] struct Program {
        source: Arc<UiBlueprint>, sandbox: Option<Sandbox>, symbols: PathInterner,
        templates: FxHashMap<SmolStr, Template>, base: Theme, themes: FxHashMap<SmolStr, Theme>,
        local: FxHashSet<SmolStr>, definitions: Vec<(SmolStr, Entry, bool)>,
        externs: FxHashMap<SmolStr, (Extern, Span)>, actions: FxHashSet<SmolStr>, custom_tags: Vec<CustomTagSpec>,
    }
    [] enum Template { Source(Vec<Node>), Checking, Compiled(Vec<Node>) }
}
impl Program {
    fn compile(
        source: Arc<UiBlueprint>,
        custom_tags: &[CustomTagSpec],
        sandbox: Option<Sandbox>,
    ) -> Checked<Self> {
        let keyframes = motion::keyframes(&source)?;
        let mut program = Self {
            source: source.clone(),
            sandbox,
            custom_tags: custom_tags.to_vec(),
            ..Self::default()
        };
        for mut node in source.declarations.iter().cloned() {
            if node.tag == "template" {
                let name = program.source.qualified(&node)?.into();
                let previous = program
                    .templates
                    .insert(name, Template::Source(node.children));
                node.span.ensure(previous.is_none(), "duplicate template")?;
                continue;
            }
            program.compile_node(&mut node, None, 1)?;
            let source = &program.source;
            let qualify = || source.qualified(&node).map(SmolStr::from);
            match node.tag.as_str() {
                "style" | "tokens" => program.base.add(source, node, &keyframes)?,
                "theme" => {
                    let target = program.themes.entry(qualify()?).or_default();
                    for child in node.children {
                        target.add(source, child, &keyframes)?;
                    }
                }
                "state" | "computed" => {
                    let path = qualify()?;
                    let computed = node.tag == "computed";
                    let unique = program.local.insert(path.clone()) && !token_path(node.name()?);
                    node.span
                        .ensure(unique, "duplicate or reserved declaration")?;
                    let entry = node.require_arg(1)?;
                    let is_expr = !matches!(entry.value, Literal(_) | Asset(_));
                    entry
                        .span
                        .ensure(!computed || is_expr, "expected a computed expression")?;
                    program.definitions.push((path, entry.clone(), computed));
                }
                "extern" => {
                    let entry = node.require_arg(1)?;
                    let kind = entry.as_str().and_then(ValueKind::named);
                    let kind = entry.need(kind, "unknown extern value kind")?;
                    let access = node.prop("read-only").map(|entry| &entry.value);
                    let contract = Extern {
                        kind,
                        read_only: matches!(access, Some(Literal(Bool(true)))),
                    };
                    let previous = program
                        .externs
                        .insert(node.name()?.into(), (contract, node.span));
                    node.span.ensure(
                        previous.is_none_or(|(old, _)| old == contract),
                        "conflicting extern declarations",
                    )?;
                }
                "action" => {
                    program.actions.insert(node.name()?.into());
                }
                "import" | "keyframes" => {}
                _ => return Err(invalid(node.span, "unknown top-level declaration").into()),
            }
        }
        let names: Vec<_> = program.templates.keys().cloned().collect();
        for name in &names {
            program.compile_template(name, Span::default(), 1)?;
        }
        Ok(program)
    }
    accessors! {
        fn compile_node(&mut self, node: &mut Node, mut locals: Option<&mut Locals>, depth: usize) -> Checked<()> = {
            self.check_limit(SandboxLimit::Depth, depth, node.span)?;
            let fallback = node.text("fallback").map(SmolStr::new);
            for entry in Arc::make_mut(&mut node.entries) {
                if let Asset(uri) = &mut entry.value {
                    *uri = self.source.asset_uri(entry.span.file_id, uri);
                } else if matches!(entry.value, Token(_)) {
                    self.check_limit(SandboxLimit::ExprOps, 1, entry.span)?;
                } else if let Some(mut expr) = entry.compile(|path| self.symbols.intern(path))? {
                    if self.sandbox.is_some() {
                        self.check_limit(SandboxLimit::ExprOps, expr.op_count(&mut |_| 1), entry.span)?;
                    }
                    expr.set_fallback(fallback.as_deref());
                    entry.value = Compiled(Arc::new(expr));
                }
            }
            let local_count = locals.as_deref().map_or(0, Locals::len);
            if let Some(locals) = locals.as_mut() {
                self.validate_element(node, locals, depth)?;
                if node.tag == "for" {
                    locals.extend(node.text("item").map(SmolStr::new));
                }
            }
            validate_flow_keys(&node.children)?;
            for child in &mut node.children {
                self.compile_node(child, locals.as_deref_mut(), depth + 1)?;
            }
            if let Some(locals) = locals {
                locals.truncate(local_count);
            }
            Ok(())
        };
        fn check_limit(&self, kind: SandboxLimit, count: usize, span: Span) -> Checked<()> =
            self.sandbox.as_ref().map_or(Ok(()), |sandbox| sandbox.policy.limits.check(kind, count, span));
        fn string_limit(&self) -> Option<usize> = Some(self.sandbox.as_ref()?.policy.limits.max_string_bytes);
        fn intern(&self, store: &mut DataStore, namespace: Option<&MountId>, path: &str,
            origin: PathOrigin, span: Span) -> Checked<PathId> = {
            let scoped = namespace.map(|mount| mount.qualify(path));
            let name = scoped.as_deref().unwrap_or(path);
            if let Some(sandbox) = &self.sandbox { sandbox.access(store, name, origin, false, span)?; }
            let id = store.path_with_origin(name, origin);
            span.ensure(store.origin(id) == Some(origin) && (origin == PathOrigin::Host || store.privacy(id) != Some(PathPrivacy::Secret)),
                "path is already owned by a different source")?;
            Ok(id)
        };
        fn theme(&self, name: &str, span: Span) -> Result<&Theme> = self.themes.get(name)
            .ok_or_else(|| invalid(span, format!("unknown theme `{name}`")));
        fn custom_tag(&self, tag: &str) -> Option<CustomTagSpec> = self.custom_tags.iter()
            .copied().find(|spec| spec.tag == tag);
        fn for_source<'a>(&'a self, node: &'a Node) -> Option<(&'a str, &'a str)> = {
            let (entry, _, key) = node.loop_inputs().ok()?;
            Some((self.symbols.resolve(entry.direct_path()?)?, key))
        };
        fn template(&self, name: &str, span: Span) -> Result<&[Node]> = match self.templates.get(name) {
            Some(Template::Compiled(body)) => Ok(body), _ => fail(span, format!("unknown template `{name}`")),
        };
        fn rules<'a>(&'a self, names: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a Rule> =
            names.filter_map(move |name| self.themes.get(name)).flat_map(|theme| &theme.rules);
    }
    fn compile_template(&mut self, name: &str, span: Span, depth: usize) -> Checked<()> {
        let template = self
            .templates
            .get_mut(name)
            .ok_or_else(|| invalid(span, format!("unknown template `{name}`")))?;
        let mut body = match template {
            Template::Compiled(_) => return Ok(()),
            Template::Checking => {
                return Err(invalid(span, format!("template cycle through `{name}`")).into());
            }
            Template::Source(body) => std::mem::take(body),
        };
        *template = Template::Checking;
        validate_flow_keys(&body)?;
        for node in &mut body {
            self.compile_node(node, Some(&mut SmallVec::new()), depth)?;
        }
        self.templates.insert(name.into(), Template::Compiled(body));
        Ok(())
    }
    fn validate_element(&mut self, node: &Node, locals: &[SmolStr], depth: usize) -> Checked<()> {
        node.validate_host_slot()?;
        if node.tag == "use" {
            let callee = self.source.qualified(node)?;
            self.compile_template(&callee, node.require_arg(0)?.span, depth + 1)?;
        }
        if let Some(spec) = self.custom_tag(&node.tag) {
            spec.validate(node)?;
        }
        for entry in node.entries.iter() {
            let span = entry.span;
            match entry.field() {
                "theme" => {
                    let name = self
                        .source
                        .canonical_name(span.file_id, entry.as_str().unwrap_or_default());
                    self.theme(&name, span)?;
                }
                field if field.starts_with("bind:") => {
                    let id = entry.need(entry.direct_path(), "binding requires a path")?;
                    let head = path_head(self.symbols.resolve(id).expect("compiled symbol"));
                    span.ensure(
                        locals.iter().all(|local| local != head),
                        "cannot bind to a loop variable",
                    )?;
                }
                field if field.starts_with("on-") && !self.actions.is_empty() => {
                    let declared = entry
                        .as_str()
                        .is_some_and(|name| self.actions.contains(name));
                    span.ensure(declared, "action is not declared")?;
                }
                field if !is_flow(&node.tag) => {
                    Effect::inline(node, field, entry)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
    accessors! {
        fn install_tokens(&self, names: &[SmolStr], store: &mut DataStore, namespace: &MountId, previous: &FxHashSet<PathId>) -> Checked<FxHashSet<PathId>> = {
            let mut active: FxHashMap<_, _> = self.base.token_entries().collect();
            for name in names {
                active.extend(self.theme(name, Span::default())?.token_entries());
            }
            let mut seen = FxHashSet::default();
            for (&name, &entry) in &active {
                let path = self.intern(store, Some(namespace), name, PathOrigin::Token, entry.span)?;
                store.set(path, self.resolve_token(entry, |name| active.get(name).copied())?);
                seen.insert(path);
            }
            for &id in previous.difference(&seen) { store.reset_source(id); }
            Ok(seen)
        };
        fn scoped_token(&self, theme: &str, names: &[SmolStr], path: &str) -> Result<UiValue> = {
            let layers = std::iter::once(theme).chain(names.iter().rev().map(SmolStr::as_str));
            let find = |name: &str| layers.clone().filter_map(|theme| self.themes.get(theme))
                .chain(std::iter::once(&self.base)).find_map(|layer| layer.tokens.get(name));
            find(path).map_or(Ok(Null), |entry| self.resolve_token(entry, find))
        };
        fn resolve_token<'a>(&self, entry: &'a Entry, find: impl Fn(&str) -> Option<&'a Entry>) -> Result<UiValue> = {
            let mut entry = entry;
            let mut seen = FxHashSet::default();
            while let Token(token) = &entry.value {
                let token = self.source.canonical_token(entry.span.file_id, token);
                entry.span.ensure(seen.insert(token.clone()), "theme token dependency cycle")?;
                entry = find(token.as_ref())
                    .ok_or_else(|| invalid(entry.span, format!("unknown theme token `{token}`")))?;
            }
            entry.need(entry.literal(), "expected a token literal")
        };
    }
}

/// Publishes the host's viewport and breakpoint. Reduced motion is mirrored from the tree.
pub fn set_environment(store: &mut DataStore, view: ViewportMetrics, breakpoint: &str) {
    let number = |value: f32| F64(value.into());
    for (name, value) in [
        ("$env.vw", number(view.size.0)),
        ("$env.vh", number(view.size.1)),
        ("$env.safe-top", number(view.safe_area.top)),
        ("$env.safe-right", number(view.safe_area.right)),
        ("$env.safe-bottom", number(view.safe_area.bottom)),
        ("$env.safe-left", number(view.safe_area.left)),
        ("$env.bp", Str(breakpoint.into())),
    ] {
        let path = store.path_with_origin(name, PathOrigin::Token);
        store.set(path, value);
    }
}
#[derive(Debug, Default)]
struct Scope<'a> {
    outer: Option<&'a Self>,
    group: SmolStr,
    theme: Option<&'a str>,
    row_key: Option<&'a ValueKey>,
    positional: bool,
    locals: &'a [(&'a str, Expr)],
    slots: Option<(&'a Self, &'a [Node])>,
}
impl<'a> Scope<'a> {
    accessors! {
        fn child(&'a self, group: SmolStr) -> Self = Self {
            outer: Some(self), group, theme: self.theme, slots: self.slots, positional: self.positional, ..Self::default()
        };
        fn lookup<'p>(&self, path: &'p str) -> Option<(&Expr, &'p str)> = {
            if token_path(path) { return None; }
            let (head, fields) = path.split_once('.').unwrap_or((path, ""));
            let (_, value) = std::iter::successors(Some(self), |scope| scope.outer)
                .find_map(|scope| scope.locals.iter().rfind(|(name, _)| *name == head))?;
            Some((value, fields))
        };
        fn project_slot(&self, name: &str) -> Option<(&'a Self, &'a [Node])> = {
            let (caller, nodes) = self.slots?;
            let mut slots = nodes.iter().filter(|node| node.tag == "slot").peekable();
            if slots.peek().is_none() {
                return (name == "default" && !nodes.is_empty()).then_some((caller, nodes));
            }
            Some((caller, &slots.find(|node| node.name().ok() == Some(name))?.children))
        };
    }
}
type Resolved = (UiValue, Option<Arc<Expr>>);
impl PropertyValue {
    accessors! {
        fn path(&self) -> Option<PathId> = match self { Self::Bound(expr) => expr.direct_path(), _ => None };
        fn resolve(&self, store: &mut DataStore, defer: bool, seed: Option<UiValue>, max_bytes: usize) -> Resolved = match self {
            Self::Literal(value) => (value.clone(), defer.then(|| Arc::new(Expr::literal(value.clone())))),
            Self::Bound(expr) => {
                let value = seed.unwrap_or_else(|| store.evaluate(expr, max_bytes).unwrap_or(Null));
                (value, Some(expr.clone()))
            }
            Self::Declaration(..) => unreachable!("motion declarations have no property value"),
        };
    }
}
fn cascade_edge((value, expr): &mut Resolved, (incoming, binding): &Resolved, clear: bool) {
    let valid = incoming.length().is_some();
    if let Some(binding) = binding {
        *expr = Some(Expr::length_or(binding, expr.take(), value, clear));
    } else if valid {
        *expr = None;
    }
    if valid {
        *value = if clear { Null } else { incoming.clone() };
    }
}

data_records! {
    [PartialEq] enum PropertyValue { Literal(UiValue), Bound(Arc<Expr>), Declaration(Arc<[Entry]>, Effect), }
    [PartialEq, Eq, Hash, Clone] struct Identity { group: SmolStr, key: SmolStr, ordinal: Option<usize>, }
    [PartialEq, Eq] enum Change { Spawned, Properties, Removed, }
    [PartialEq, Eq] enum SessionCompatibility { Preserve, Reset, }
    [Default] struct SessionResets { nodes: FxHashSet<NodeId>, focus: Option<NodeId>, reload: bool }
    /// Source-level contract for an opt-in third-party tag.
    [Clone, Copy] pub struct CustomTagSpec { pub tag: &'static str, pub props: &'static [CustomPropSpec], }
    /// Required properties are validated on the element. Reactive consumers still check the runtime kind.
    [Clone, Copy] pub struct CustomPropSpec { pub name: &'static str, pub kind: ValueKind, pub required: bool, }
    /// Coalesced changes since the last delta drain, in node ID order.
    [Default, PartialEq, Eq] pub struct MountDelta {
        pub spawned: Vec<NodeId>, pub props_changed: Vec<NodeId>, pub removed: Vec<NodeId>,
        /// Reused nodes whose controller-owned interaction should be cancelled.
        pub sessions_reset: Vec<NodeId>,
    }
    /// A Rust child attached directly to a blueprint container without a host slot.
    [Clone, Copy, PartialEq, Eq] pub struct MountOwnership { pub parent: NodeId, pub child: NodeId }
    [] struct Desired {
        node: MountedNode, actions: EventActions,
        confirmation: Option<bool>, seeds: Vec<Option<UiValue>>, children: Vec<Self>, positional: bool,
    }
    [] struct MountedNode {
        identity: Identity, tag: SmolStr, span: Span, props: Vec<Property>,
        state: PseudoState, forced: Option<PseudoState>, active: Vec<Property>, effects: Option<Box<Effects>>,
        max_string_bytes: Option<usize>, writes: WriteBindings, host_container: bool,
    }
}
#[derive(Debug, PartialEq)]
struct Property(SmolStr, PropertyValue, PseudoState, Option<Span>);
type EventActions = SmallVec<[(SmolStr, ActionId); 2]>;
type WriteBindings = SmallVec<[(SmolStr, WriteBinding); 1]>;
struct Expansion<'a> {
    program: &'a Program,
    store: &'a mut DataStore,
    namespace: &'a MountId,
    themes: &'a [SmolStr],
    watched: FxHashSet<PathId>,
    scoped_tokens: FxHashSet<PathId>,
    visits: usize,
    bindings: usize,
}
impl Expansion<'_> {
    fn bind(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<Expr> {
        let program = self.program;
        let sandbox = program.sandbox.as_ref();
        let symbol = |id| program.symbols.resolve(id).expect("compiled symbol");
        if sandbox.is_some() && matches!(entry.value, Compiled(_) | Token(_)) {
            self.count_binding(entry.span)?;
            if let Compiled(expr) = &entry.value {
                let cost = expr.op_count(&mut |id| {
                    scope.lookup(symbol(id)).map_or(1, |(arg, fields)| {
                        arg.op_count(&mut |_| 1)
                            .saturating_add(usize::from(!fields.is_empty()))
                    })
                });
                program.check_limit(SandboxLimit::ExprOps, cost, entry.span)?;
            }
        }
        let mut error = None;
        let mut resolve = |name: &str| {
            if let Some((local, fields)) = scope.lookup(name) {
                return if fields.is_empty() {
                    local.clone()
                } else {
                    local.project(fields)
                };
            }
            let file = entry.span.file_id;
            let (path, origin) = program
                .source
                .path_name(file, name, |p| program.local.contains(p));
            let global = origin == PathOrigin::Host || is_system_token(name);
            match self.intern(
                scope
                    .theme
                    .filter(|_| origin == PathOrigin::Token && !global),
                !global,
                &path,
                origin,
                entry.span,
            ) {
                Ok(id) => Expr::Direct(id),
                Err(issue) => {
                    error.get_or_insert(issue);
                    Expr::literal(Null)
                }
            }
        };
        let expr = match &entry.value {
            Compiled(expr) => expr.substitute(&mut |id| resolve(symbol(id))),
            Token(token) => resolve(token),
            _ => Expr::literal(entry.literal().expect("compiled literal")),
        };
        error.map_or(Ok(expr), Err)
    }
    accessors! {
        fn intern(&mut self, theme: Option<&str>, scoped: bool, path: &str, origin: PathOrigin, span: Span) -> Checked<PathId> = {
            let name = theme.map(|theme| format_smolstr!("$theme::{theme}::{path}"));
            let id = self.program.intern(self.store, scoped.then_some(self.namespace), name.as_deref().unwrap_or(path), origin, span)?;
            if let Some(theme) = theme && self.scoped_tokens.insert(id) {
                self.store.set(id, self.program.scoped_token(theme, self.themes, path)?);
            }
            Ok(id)
        };
        fn count_binding(&mut self, span: Span) -> Checked<()> = {
            self.bindings += 1;
            self.program.check_limit(SandboxLimit::Bindings, self.bindings, span)
        };
        fn visit(&mut self, span: Span) -> Checked<()> = {
            self.visits += 1;
            self.program.check_limit(SandboxLimit::Nodes, self.visits, span)
        };
        fn evaluate(&mut self, expr: &Expr, span: Span) -> Checked<UiValue> = {
            let max_bytes = self.program.string_limit().unwrap_or(usize::MAX);
            self.store.evaluate(expr, max_bytes).map_err(|_| SandboxLimit::StringBytes.issue(max_bytes, span))
        };
        fn install(&mut self, previous: &Definitions, writes: &FxHashSet<SmolStr>) -> Checked<Definitions> = {
            let program = self.program;
            let mut next = Definitions::default();
            for &id in &previous.externs { self.store.release_extern(id); }
            for (name, &(contract, span)) in &program.externs {
                let id = self.store.register_extern(name, contract).map_err(|_| invalid(span, format!("incompatible extern `{name}`")))?;
                next.externs.push(id);
            }
            let scope = Scope::default();
            let mut first_computed = None;
            let mut defaults = Vec::new();
            let mut changes = Vec::new();
            for (name, entry, computed) in &program.definitions {
                let path = program.intern(self.store, Some(self.namespace), name, PathOrigin::Local, entry.span)?;
                if *computed {
                    next.computed.insert(path);
                    first_computed.get_or_insert(entry.span);
                    let expr = self.bind(&scope, entry)?;
                    changes.push((path, Some(Computed::new(expr, program.string_limit(), entry.span))));
                } else {
                    next.state.insert(path);
                    defaults.push((path, entry, writes.contains(name)));
                }
            }
            for &id in previous.state.difference(&next.state) { self.store.reset_source(id); }
            changes.extend(previous.computed.difference(&next.computed).map(|&id| (id, None)));
            self.store
                .replace_computed_internal(changes)
                .map_err(|error| invalid(first_computed.unwrap_or_default(), error.to_string()))?;
            defaults.retain(|&(path, entry, write)| {
                if !write && self.store.is_initialized(path) { return false; }
                if let Some(value) = entry.literal() { self.store.set(path, value); return false; }
                true
            });
            for (path, entry, _) in defaults {
                self.store.settle(Some(&next.computed))?;
                let expr = self.bind(&scope, entry)?;
                let value = self.evaluate(&expr, entry.span)?;
                self.store.set(path, value);
            }
            Ok(next)
        };
        fn read(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<UiValue> = {
            let expr = self.bind(scope, entry)?;
            self.watched.extend(expr.dependencies());
            self.evaluate(&expr, entry.span)
        };
        fn children(&mut self, scope: &Scope<'_>, nodes: &[Node], depth: usize) -> Checked<Vec<Desired>> = {
            let mut out = Vec::new();
            self.expand(scope, nodes, &mut out, depth)?;
            let mut seen = FxHashSet::default();
            for Desired { node, .. } in &out {
                let key = &node.identity;
                node.span.ensure(key.ordinal.is_some() || seen.insert(key), "duplicate sibling key")?;
            }
            Ok(out)
        };
    }
    fn expand(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let mut ordinals = FxHashMap::<&str, usize>::default();
        let row_key = scope.row_key.filter(|_| nodes.len() == 1);
        let program = self.program;
        let mut loops = FxHashMap::default();
        for node in nodes.iter().filter(|n| n.tag == "for" && n.key().is_none()) {
            if let Some(key) = program.for_source(node) {
                *loops.entry(key).or_insert(0_usize) += 1;
            }
        }
        for node in nodes {
            self.visit(node.span)?;
            self.program
                .check_limit(SandboxLimit::Depth, depth, node.span)?;
            let tag = node.tag.as_str();
            let flow = is_flow(tag);
            let key = node.key().map(SmolStr::new).or_else(|| {
                row_key.filter(|_| !flow).map(|key| match key {
                    ValueKey::Str(text) => text.as_ref().into(),
                    ValueKey::I64(value) => format_smolstr!("{value}"),
                    _ => format_smolstr!("{key:?}"),
                })
            });
            let ordinal = ordinals.entry(tag).or_default();
            let identity = Identity {
                group: scope.group.clone(),
                ordinal: key.is_none().then_some(*ordinal),
                key: key.unwrap_or_else(|| tag.into()),
            };
            *ordinal += 1;
            let source = &program.source;
            let theme = node
                .text("theme")
                .map(|name| source.canonical_name(node.span.file_id, name));
            let theme = theme.as_deref().or(scope.theme);
            let mut child = Scope {
                theme,
                ..scope.child(SmolStr::default())
            };
            if !flow {
                out.push(self.element(&child, node, identity, depth)?);
                continue;
            }
            child.row_key = row_key;
            child.positional |= identity.ordinal.is_some();
            child.group = if tag == "slot" {
                format_smolstr!(
                    "{}/slot:{:?}:{:?}:{:?}",
                    scope.group,
                    node.name()?,
                    identity.key,
                    identity.ordinal
                )
            } else {
                format_smolstr!("{}/{:?}:{:?}", scope.group, identity.key, identity.ordinal)
            };
            let args;
            let mut children = node.children.as_slice();
            match tag {
                "if" => {
                    let entry = node.require_arg(0)?;
                    match self.read(scope, entry)? {
                        Bool(true) => {}
                        Bool(false) | Null => continue,
                        _ => {
                            return Err(
                                invalid(entry.span, "condition must resolve to a boolean").into()
                            );
                        }
                    }
                }
                "for" => {
                    let source = program
                        .for_source(node)
                        .filter(|key| loops.get(key) == Some(&1));
                    if node.key().is_none()
                        && let Some((path, key)) = source
                    {
                        child.group = format_smolstr!("{}/for:{path:?}:{key:?}", scope.group);
                        child.positional = scope.positional;
                    }
                    self.rows(
                        &child,
                        node,
                        out,
                        depth + 1,
                        node.key().is_some() || source.is_some(),
                    )?;
                    continue;
                }
                "use" => {
                    let values = node
                        .entries
                        .iter()
                        .filter_map(|entry| Some((use_argument(entry)?, entry)))
                        .map(|(name, entry)| Ok((name, self.bind(scope, entry)?)));
                    args = values.collect::<Checked<SmallVec<[_; 2]>>>()?;
                    child.locals = &args;
                    child.outer = None;
                    child.slots = Some((scope, children));
                    children = program.template(&source.qualified(node)?, node.span)?;
                }
                _ => {
                    let projected = scope.project_slot(node.name()?);
                    let (caller, projected) = projected.unwrap_or((scope, children));
                    child.outer = Some(caller);
                    child.slots = caller.slots;
                    children = projected;
                }
            };
            self.expand(&child, children, out, depth + 1)?;
        }
        Ok(())
    }
    fn rows(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        out: &mut Vec<Desired>,
        depth: usize,
        stable: bool,
    ) -> Checked<()> {
        let (input, item, key) = node.loop_inputs()?;
        let caller = scope.outer.expect("loop caller");
        let rows = match self.read(caller, input)? {
            List(rows) => rows,
            Null => return Ok(()),
            _ => return Err(invalid(input.span, "`for` requires a list value").into()),
        };
        self.program
            .check_limit(SandboxLimit::ForItems, rows.len(), input.span)?;
        let mut seen = FxHashSet::default();
        for row in rows.iter() {
            self.visit(input.span)?;
            let field = match row {
                Object(fields) => fields.get(key),
                _ => (key == "self").then_some(row),
            };
            let value = field.and_then(|v| ValueKey::try_from(v).ok());
            let Some(value) = value.filter(|v| *v != ValueKey::Null) else {
                return Err(
                    invalid(input.span, format!("row requires a stable `{key}` key")).into(),
                );
            };
            if let ValueKey::Str(text) = &value {
                self.program
                    .check_limit(SandboxLimit::StringBytes, text.len(), input.span)?;
            }
            let group = format_smolstr!("{}/{value:?}", scope.group);
            input
                .span
                .ensure(seen.insert(value.clone()), "duplicate row key")?;
            let locals = [(item, Expr::literal(row.clone()))];
            let child = Scope {
                locals: &locals,
                row_key: stable.then_some(&value),
                ..scope.child(group)
            };
            self.expand(&child, &node.children, out, depth)?;
        }
        Ok(())
    }
    fn element(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        identity: Identity,
        depth: usize,
    ) -> Checked<Desired> {
        let mut props = Vec::new();
        let key = node.key();
        let spec = self.program.custom_tag(&node.tag);
        let namespace = self.program.source.namespace(node.span.file_id);
        let class = node.text("class").unwrap_or_default();
        let names = self.themes.iter().map(SmolStr::as_str).chain(scope.theme);
        let applies = |rule: &&Rule| {
            rule.namespace == namespace && rule.selector.matches(&node.tag, class, key)
        };
        let base = self.program.base.rules.iter();
        let rules = base.chain(self.program.rules(names));
        let mut rules: SmallVec<[_; 8]> = rules.filter(applies).collect();
        rules.sort_by_key(|rule| rule.selector.specificity);
        for rule in rules {
            for (decl, effect) in &rule.properties {
                let prop = canonical_property(&node.tag, &decl.tag);
                let value = match effect {
                    Some(effect) => {
                        PropertyValue::Declaration(decl.entries.clone(), effect.clone())
                    }
                    None => self.property(scope, prop, decl.require_arg(0)?, spec)?,
                };
                props.push(Property(
                    prop.into(),
                    value,
                    rule.selector.states,
                    Some(decl.span),
                ));
            }
        }
        let mut actions = SmallVec::new();
        let mut writes = WriteBindings::new();
        let sandbox = self.program.sandbox.as_ref();
        let mut confirmation = sandbox.map(|_| false);
        let commit = node
            .text("commit")
            .and_then(commit_policy)
            .unwrap_or_default();
        for entry in node.entries.iter() {
            let field = entry.field();
            if matches!(
                field,
                "class" | "id" | "key" | "commit" | "theme" | "fallback"
            ) {
                continue;
            }
            if let Some(event) = field.strip_prefix("on-") {
                let action = entry.require_text("expected an action")?;
                let qualified;
                let action = if let Some(sandbox) = sandbox {
                    qualified = sandbox.action(action, entry.span)?;
                    if sandbox.confirmation(&qualified).is_some() {
                        confirmation = Some(true);
                    }
                    qualified.as_str()
                } else {
                    action
                };
                let id = self.store.action_interner_mut().intern(action);
                actions.push((event.into(), id));
                continue;
            }
            let (prop, binding) = prop_name(&node.tag, field);
            let value = if !binding && let Some(effect) = Effect::inline(node, prop, entry)? {
                PropertyValue::Declaration(Arc::from([entry.clone()]), effect)
            } else {
                self.property(scope, prop, entry, spec)?
            };
            if binding {
                let path = entry.need(value.path(), "cannot bind to a scoped value")?;
                let name = self.store.resolve_path(path).unwrap_or_default();
                if let Some(sandbox) = sandbox
                    && let Some(origin) = self.store.origin(path)
                {
                    sandbox.access(self.store, name, origin, true, entry.span)?;
                }
                entry
                    .span
                    .ensure(self.store.is_writable(path), "binding path is read-only")?;
                writes.push((prop.into(), WriteBinding { path, commit }));
            }
            props.push(Property(
                prop.into(),
                value,
                PseudoState::empty(),
                Some(entry.span),
            ));
        }
        if sandbox.is_some() {
            self.check_edge_bindings(&props)?;
        }
        writes.sort_by(|(left, _), (right, _)| left.cmp(right));
        let max_string_bytes = self.program.string_limit();
        let seeds = if max_string_bytes.is_some() {
            props
                .iter()
                .map(|Property(_, value, _, span)| match value {
                    PropertyValue::Bound(expr) => {
                        self.evaluate(expr, span.unwrap_or_default()).map(Some)
                    }
                    _ => Ok(None),
                })
                .collect::<Checked<_>>()?
        } else {
            Vec::new()
        };
        Ok(Desired {
            node: MountedNode {
                identity,
                tag: node.tag.clone(),
                span: node.span,
                props,
                state: PseudoState::empty(),
                forced: None,
                active: Vec::new(),
                effects: None,
                max_string_bytes,
                writes,
                host_container: node.tag == "host_slot" || spec.is_some(),
            },
            actions,
            confirmation,
            seeds,
            children: self.children(scope, &node.children, depth + 1)?,
            positional: scope.positional,
        })
    }
    accessors! {
        fn check_edge_bindings(&mut self, props: &[Property]) -> Checked<()> = {
            let mut cost: FxHashMap<&str, (usize, usize)> = FxHashMap::default();
            for Property(name, value, _, span) in props {
                let (PropertyValue::Bound(expr), Some((group, sides))) = (value, edges(name)) else { continue; };
                let span = span.unwrap_or_default();
                let ops = expr.op_count(&mut |_| 1) + 1;
                for (i, &side) in sides.iter().enumerate().filter(|(_, side)| name == group || name == **side) {
                    if i != 0 && name == group { self.count_binding(span)?; }
                    let (total, depth) = cost.entry(side).or_insert((1, 0));
                    *total += ops;
                    *depth += 1;
                    self.program.check_limit(SandboxLimit::ExprOps, *total, span)?;
                    self.program.check_limit(SandboxLimit::Depth, *depth, span)?;
                }
            }
            Ok(())
        };
        fn property(&mut self, scope: &Scope<'_>, name: &str, entry: &Entry, spec: TagSpec) -> Checked<PropertyValue> = {
            if let Asset(uri) = &entry.value
                && matches!(name, "texture" | "material")
            {
                self.program
                    .check_limit(SandboxLimit::ExprOps, 1, entry.span)?;
                self.count_binding(entry.span)?;
                let path = self.store.path(uri.as_str());
                return Ok(PropertyValue::Bound(Arc::new(Expr::Direct(path))));
            }
            let value = if let Some(value) = entry.constant() {
                value
            } else {
                let expr = self.bind(scope, entry)?;
                if expr.dependencies().next().is_some() {
                    return Ok(PropertyValue::Bound(Arc::new(expr)));
                }
                self.evaluate(&expr, entry.span)?
            };
            let value = match spec.and_then(|spec| spec.kind(name)) {
                Some(kind) => coerce_kind(value, kind),
                None if !matches!(entry.value, Literal(_)) && typed_property(name) => parse_literal(&value).unwrap_or(value),
                None => value,
            };
            Ok(PropertyValue::Literal(value))
        };
    }
}
impl MountedNode {
    accessors! {
        fn session_compatibility(&self, next: &Self, ancestor_reset: bool, positional: bool, reload: bool) -> SessionCompatibility = {
            use SessionCompatibility::*;
            let same = if reload { !positional && next.identity.ordinal.is_none() } else { self.identity == next.identity && self.span == next.span };
            if same && !ancestor_reset && self.tag == next.tag && self.writes == next.writes { Preserve } else { Reset }
        };
        fn properties(&self) -> impl Iterator<Item = (usize, &Property)> = self.props.iter()
            .chain(&self.active).enumerate().filter(|(_, Property(_, _, states, _))| self.state.contains(*states));
        fn sync_pseudo(&mut self, actual: PseudoState) -> bool = {
            let state = self.forced.unwrap_or(actual);
            std::mem::replace(&mut self.state, state) != state
        };
    }
}

accessors! {
    fn parse_literal(value: &UiValue) -> Option<UiValue> = literal_string(value.as_str()?)?;
}
fn coerce_kind(value: UiValue, kind: ValueKind) -> UiValue {
    if kind == ValueKind::Length
        && value != Null
        && let Some(length) = value.length()
    {
        return UiValue::Length(length);
    }
    if matches!(kind, ValueKind::Length | ValueKind::Color)
        && let Some(parsed) = parse_literal(&value)
        && ValueKind::from(&parsed) == kind
    {
        return parsed;
    }
    value
}
impl CustomTagSpec {
    accessors! {
        fn kind(self, name: &str) -> Option<ValueKind> = Some(self.props.iter().find(|prop| canonical_property(self.tag, prop.name) == name)?.kind);
    }
    fn validate(&self, node: &Node) -> Result<()> {
        let tag = self.tag;
        for &CustomPropSpec {
            name,
            kind,
            required,
        } in self.props
        {
            let expected = canonical_property(tag, name);
            let found = |entry: &&Entry| prop_name(tag, entry.field()).0 == expected;
            if let Some(entry) = node.entries.iter().rfind(found) {
                let bad_kind = |value| ValueKind::from(&coerce_kind(value, kind)) != kind;
                if entry.constant().is_some_and(bad_kind) {
                    return fail(
                        entry.span,
                        format!("`{tag}` property `{name}` requires {kind:?}"),
                    );
                }
            } else if required {
                return fail(node.span, format!("`{tag}` requires `{name}`"));
            }
        }
        Ok(())
    }
}

type ActiveProps = SmallVec<[(SmolStr, UiValue); 2]>;

data_records! { [Default] pub(crate) struct MountChanges {
    pub(crate) owner: u64, pub(crate) structural_dirty: bool,
    values: FxHashMap<NodeId, ActiveProps>, pending: FxHashMap<NodeId, Change>,
    sessions_reset: FxHashSet<NodeId>,
} }
impl MountChanges {
    accessors! {
        fn props(&self, id: NodeId) -> &[(SmolStr, UiValue)] = self.values.get(&id).map_or(&[], |props| props.as_slice());
        fn changed(&mut self, id: NodeId) -> () = { self.pending.entry(id).or_insert(Change::Properties); };
    }
    fn replace(&mut self, id: NodeId, values: ActiveProps, effects_changed: bool) {
        if self.props(id) != values.as_slice() || effects_changed {
            self.changed(id);
            self.values.insert(id, values);
        }
    }
    pub(crate) fn update_binding(&mut self, id: NodeId, prop: &str, value: &UiValue) {
        if let Some((_, current)) = self
            .values
            .get_mut(&id)
            .and_then(|props| props.iter_mut().find(|(name, _)| name == prop))
            && current != value
        {
            current.clone_from(value);
            self.changed(id);
        }
    }
    accessors! {
        fn remove(&mut self, id: NodeId, host_container: bool) -> () = {
            self.values.remove(&id);
            self.sessions_reset.remove(&id);
            if self.pending.remove(&id) != Some(Change::Spawned) || host_container { self.pending.insert(id, Change::Removed); }
        };
    }
}

data_records! {
    [Default] struct Definitions { externs: Vec<PathId>, state: FxHashSet<PathId>, computed: FxHashSet<PathId> }
    /// The compiled source and retained node identities for one mounted template.
    [] pub struct MountedBlueprint {
        tree: TreeId, store: StoreId, root: NodeId, template: SmolStr, namespace: MountId, program: Program,
        nodes: SparseSecondaryMap<NodeId, MountedNode>, changes: Rc<RefCell<MountChanges>>, themes: ThemeStack,
        tokens: FxHashSet<PathId>, scoped_tokens: FxHashSet<PathId>, definitions: Definitions, watched: FxHashSet<PathId>,
        unmounted: bool,
    }
}
impl MountedBlueprint {
    accessors! {
        pub fn root(&self) -> NodeId = self.root;
        pub fn tree_id(&self) -> TreeId = self.tree;
        pub(crate) fn source(&self) -> &Arc<UiBlueprint> = &self.program.source;
        /// The prefix for this mount's local declarations and design tokens.
        pub fn namespace(&self) -> &MountId = &self.namespace;
        pub(crate) fn sandbox(&self) -> Option<&Sandbox> = self.program.sandbox.as_ref();
        pub fn source_span(&self, id: NodeId) -> Option<Span> = Some(self.nodes.get(id)?.span);
        pub fn tag(&self, id: NodeId) -> Option<&str> = Some(self.nodes.get(id)?.tag.as_str());
        /// Finds an explicitly declared host slot by ID. Repeated IDs resolve in slot order.
        pub fn host_slot(&self, id: &str) -> Option<NodeId> = self.nodes.iter().find_map(|(node, mounted)|
            (mounted.tag == "host_slot" && mounted.identity.key == id).then_some(node));
        pub fn is_host_container(&self, id: NodeId) -> bool = self.nodes.get(id).is_some_and(|node| node.host_container);
        /// Reports undeclared Rust attachments in node and sibling order on demand.
        pub fn check_ownership(&self, tree: &UiTree) -> impl Iterator<Item = MountOwnership> =
            std::iter::once(self.root).chain(self.nodes.keys())
                .filter(move |&id| self.tree == tree.id() && !self.is_host_container(id))
                .flat_map(move |parent| tree.children(parent).iter().copied().filter_map(move |child|
                    (!self.nodes.contains_key(child)).then_some(MountOwnership { parent, child })));
        fn check_store(&self, store: &DataStore) -> Result<()> =
            Span::default().ensure(self.store == store.id(), "mount belongs to a different DataStore");
        fn check_owner(&self, tree: &UiTree, store: &DataStore) -> Result<()> = {
            Span::default().ensure(self.tree == tree.id(), "mount belongs to a different UI tree")?;
            self.check_store(store)
        };
        /// Returns the authored value after the latest binding flush. Edge shorthands expose their longhands.
        pub fn active_prop(&self, id: NodeId, prop: &str) -> Option<UiValue> =
            find_prop(self.changes.borrow().props(id), canonical_property(self.tag(id)?, prop)).cloned();
        /// Returns applicable motion or cue declarations in ascending cascade order.
        pub fn style_declarations(&self, id: NodeId, name: &str) -> impl Iterator<Item = &[Entry]> =
            self.nodes.get(id).into_iter().flat_map(MountedNode::properties).filter_map(move |(_, Property(prop, value, _, _))| match value {
                PropertyValue::Declaration(entries, _) if prop == name => Some(entries.as_ref()),
                _ => None,
            });
        /// Returns the source of the last applicable authored declaration.
        pub fn property_source(&self, id: NodeId, property: &str) -> Option<Span> = {
            let node = self.nodes.get(id)?;
            let property = canonical_property(&node.tag, property);
            node.props.iter().rev().find_map(|Property(name, _, states, span)| {
                let applies = name == property || edges(name).is_some_and(|(group, sides)| name == group && sides.contains(&property));
                (applies && node.state.contains(*states)).then_some(*span).flatten()
            })
        };
        /// Returns the host's confirmation prompt for a sandboxed action.
        pub fn action_confirmation(&self, store: &DataStore, action: ActionId) -> Option<&str> =
            { self.check_store(store).ok()?; self.sandbox()?.confirmation(store.action_interner().resolve(action)?) };
        pub fn take_delta(&mut self) -> MountDelta = {
            let mut delta = MountDelta::default();
            let mut changes = self.changes.borrow_mut();
            delta.sessions_reset.extend(changes.sessions_reset.drain());
            for (id, change) in changes.pending.drain() {
                match change {
                    Change::Spawned => &mut delta.spawned,
                    Change::Properties => &mut delta.props_changed,
                    Change::Removed => &mut delta.removed,
                }
                .push(id);
            }
            for ids in [
                &mut delta.spawned,
                &mut delta.props_changed,
                &mut delta.removed,
                &mut delta.sessions_reset,
            ] {
                ids.sort_unstable();
            }
            delta
        };
    }
    pub(crate) fn ensure_mounted(&self) -> Checked<()> {
        if self.unmounted {
            return Err(ValidationIssue {
                kind: ValidationKind::Unmounted,
                span: Span::default(),
                message: "blueprint has been unmounted".into(),
            });
        }
        Ok(())
    }
    pub fn flush(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<FlushStats> {
        self.check_owner(tree, store)?;
        if self.unmounted {
            return Ok(FlushStats::default());
        }
        let derived = store.evaluate_derived(tree);
        if self.changes.borrow().structural_dirty {
            let mut stats = self.apply(tree, store, None, None)?;
            stats.derived_evaluated += derived;
            return Ok(stats);
        }
        Ok(self.flush_changes(tree, store, derived))
    }

    fn flush_changes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        derived: usize,
    ) -> FlushStats {
        self.refresh_pseudo(tree, store);
        let owner = self.changes.borrow().owner;
        let stats = store.flush_bindings(tree, derived, Some(owner));
        self.refresh_pseudo(tree, store);
        stats
    }

    fn refresh_pseudo(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let changed: SmallVec<[_; 8]> = tree
            .drain_pseudo_dirty(|id| self.nodes.contains_key(*id))
            .collect();
        for id in changed {
            let node = &mut self.nodes[id];
            if node.sync_pseudo(tree.pseudo_state(id)) {
                refresh_node(tree, store, id, node, &self.changes, false, &mut []);
            }
        }
    }
    accessors! {
        /// Previews a cascade state while preserving the tree's actual input state.
        pub fn force_pseudo(&mut self, tree: &mut UiTree, store: &mut DataStore,
            id: NodeId, forced: Option<PseudoState>) -> bool = {
            if self.check_owner(tree, store).is_err() || tree.kind(id).is_none() { return false; }
            let Some(node) = self.nodes.get_mut(id) else { return false };
            node.forced = forced;
            if node.sync_pseudo(tree.pseudo_state(id)) {
                refresh_node(tree, store, id, node, &self.changes, false, &mut []);
            }
            true
        };
        /// Applies theme layers in order. Subtree theme overrides retain precedence.
        pub fn set_themes(&mut self, tree: &mut UiTree, store: &mut DataStore,
            names: impl IntoIterator<Item = SmolStr>) -> Result<()> = {
            self.check_owner(tree, store)?;
            self.ensure_mounted()?;
            let themes: ThemeStack = names.into_iter().collect();
            if self.themes != themes {
                self.apply(tree, store, None, Some(themes))?;
            }
            Ok(())
        };
        /// Updates the top cascade tier. Clearing a property reveals its underlying value.
        pub fn set_transition_value(&mut self, tree: &mut UiTree, store: &mut DataStore,
            id: NodeId, property: &str, value: Option<UiValue>) -> bool = {
            if self.check_owner(tree, store).is_err() || tree.kind(id).is_none() { return false; }
            let Some(node) = self.nodes.get_mut(id) else { return false };
            let prop = canonical_property(&node.tag, property);
            let position = node.active.iter().position(|Property(name, _, _, _)| name == prop);
            match (position, value.map(PropertyValue::Literal)) {
                (Some(i), Some(value)) if node.active[i].1 != value => node.active[i].1 = value,
                (None, Some(value)) => node.active.push(Property(prop.into(), value, PseudoState::empty(), None)),
                (Some(i), None) => { node.active.remove(i); }
                _ => return false,
            }
            refresh_node(tree, store, id, node, &self.changes, false, &mut []);
            true
        };
        /// Removes the mount from its owning tree and returns its final delta.
        /// A different owner yields an empty delta.
        pub fn unmount(&mut self, tree: &mut UiTree, store: &mut DataStore) -> MountDelta = {
            if self.check_owner(tree, store).is_err() || self.unmounted { return MountDelta::default(); }
            self.unmounted = true;
            store.watch(&self.changes, &std::mem::take(&mut self.watched), &self.watched);
            self.changes.borrow_mut().structural_dirty = false;
            let root = std::mem::take(&mut self.root);
            self.remove(tree, store, root);
            let Definitions { externs, state, computed } = std::mem::take(&mut self.definitions);
            let _ = store.replace_computed(computed.into_iter().map(|id| (id, None)));
            for id in state.into_iter().chain(self.tokens.drain()).chain(self.scoped_tokens.drain()) { store.reset_source(id); }
            for path in externs { store.release_extern(path); }
            for (id, node) in self.nodes.drain() {
                self.changes.borrow_mut().remove(id, node.host_container);
                store.unsubscribe_node(tree.id(), id);
            }
            store.clear_mount_work(tree.id(), self.changes.borrow().owner);
            store.release_namespace(&self.namespace);
            self.take_delta()
        };
        fn apply(&mut self, tree: &mut UiTree, store: &mut DataStore,
            replacement: Option<(Program, &FxHashSet<SmolStr>)>, themes: Option<ThemeStack>) -> Checked<FlushStats> = {
            let program = replacement.as_ref().map_or(&self.program, |(program, _)| program);
            let namespace = &self.namespace;
            let next_themes = themes.as_deref().unwrap_or(&self.themes);
            let names = self.themes.iter().chain(next_themes).map(SmolStr::as_str);
            let rebuild = replacement.is_some()
                || program.sandbox.is_some()
                || themes.is_none()
                || !self.watched.is_empty()
                || !self.scoped_tokens.is_empty()
                || program.rules(names).next().is_some();
            let mounting = self.root == NodeId::default();
            if mounting && !store.claim_namespace(namespace) {
                return Err(invalid(Span::default(), "mount namespace is already in use").into());
            }
            let prepared = store.transaction(|store| {
                store.sync_tree_tokens(tree);
                store.sync_localizer();
                let tokens = (themes.is_some() || replacement.is_some())
                    .then(|| program.install_tokens(next_themes, store, namespace, &self.tokens)).transpose()?;
                let mut expansion = Expansion { program, store, namespace, themes: next_themes,
                    watched: FxHashSet::default(), scoped_tokens: FxHashSet::default(), visits: 0, bindings: 0 };
                let definitions = replacement.as_ref().map(|(_, writes)| expansion.install(&self.definitions, writes)).transpose()?;
                let derived = expansion.store.settle(definitions.as_ref().map(|defs| &defs.computed))?;
                let desired = if rebuild {
                    let template = program.template(&self.template, Span::default())?;
                    let nodes = expansion.children(&Scope::default(), template, 1)?;
                    for &id in self.scoped_tokens.difference(&expansion.scoped_tokens) { expansion.store.reset_source(id); }
                    Some((nodes, expansion.watched, expansion.scoped_tokens))
                } else { None };
                Ok((tokens, definitions, desired, derived))
            });
            if mounting && prepared.is_err() { store.release_namespace(namespace); }
            let (tokens, definitions, desired, derived) = prepared?;
            if let Some(defs) = definitions { self.definitions = defs; }
            if let Some(tokens) = tokens { self.tokens = tokens; }
            if let Some(themes) = themes { self.themes = themes; }
            store.sync_tree_language(tree);
            let Some((desired, watched, scoped_tokens)) = desired else {
                return Ok(self.flush_changes(tree, store, derived));
            };
            store.watch(&self.changes, &self.watched, &watched);
            self.watched = watched;
            self.scoped_tokens = scoped_tokens;
            self.changes.borrow_mut().structural_dirty = false;
            self.nodes.retain(|id, node| {
                if tree.kind(id).is_some() { return true; }
                self.changes.borrow_mut().remove(id, node.host_container);
                store.unsubscribe_node(tree.id(), id);
                false
            });
            if tree.kind(self.root).is_none() {
                self.root = tree.spawn(NodeKind::Box, NodeStyle::default());
            }
            let mut resets = SessionResets { reload: replacement.is_some(), ..Default::default() };
            self.reconcile(tree, store, self.root, desired, false, &mut resets);
            let stats = self.flush_changes(tree, store, derived);
            if let Some(id) = resets.focus {
                tree.recover_reset_focus(id, |id| resets.nodes.contains(&id)
                    || resets.reload && self.nodes.get(id).is_some_and(|node| node.identity.ordinal.is_some()));
            }
            let mut changes = self.changes.borrow_mut();
            for id in resets.nodes {
                if changes.pending.get(&id) != Some(&Change::Spawned) { changes.sessions_reset.insert(id); }
            }
            drop(changes);
            if let Some((program, _)) = replacement { self.program = program; }
            self.refresh_pseudo(tree, store);
            Ok(stats)
        };
    }
    fn reconcile(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        parent: NodeId,
        desired: Vec<Desired>,
        ancestor_reset: bool,
        resets: &mut SessionResets,
    ) {
        let children = tree.children(parent);
        if children.is_empty() && desired.is_empty() {
            return;
        }
        let mut old: SmallVec<[NodeId; 16]> = children
            .iter()
            .copied()
            .filter(|id| self.nodes.contains_key(*id))
            .collect();
        let has_external = old.len() != children.len();
        let prefix = old
            .iter()
            .zip(&desired)
            .take_while(|(id, item)| self.nodes[**id].identity == item.node.identity)
            .count();
        let mut keys: FxHashMap<_, _> = old
            .iter()
            .enumerate()
            .skip(prefix)
            .map(|(index, &id)| (self.nodes[id].identity.clone(), index))
            .collect();
        let mut next = SmallVec::<[NodeId; 16]>::with_capacity(desired.len());
        for (index, mut item) in desired.into_iter().enumerate() {
            let mut node = item.node;
            let previous = (index < prefix)
                .then_some(index)
                .or_else(|| keys.remove(&node.identity))
                .filter(|&i| self.nodes[old[i]].tag != "host_slot" || node.tag == "host_slot");
            let spawned = previous.is_none();
            let mut reset = false;
            let id = if let Some(index) = previous {
                let id = std::mem::take(&mut old[index]);
                reset = self.nodes[id].session_compatibility(
                    &node,
                    ancestor_reset,
                    item.positional,
                    resets.reload,
                ) == SessionCompatibility::Reset;
                if reset {
                    if tree.focused() == Some(id) {
                        tree.cancel_text_editing(id);
                        tree.set_focus(None);
                        resets.focus = Some(id);
                    }
                    tree.reset_interactive_state(id);
                    resets.nodes.insert(id);
                }
                id
            } else {
                let id = tree.spawn(kind(&node.tag), NodeStyle::default());
                self.changes
                    .borrow_mut()
                    .pending
                    .insert(id, Change::Spawned);
                tree.append_child(parent, id).expect("mounted parent");
                if node.identity.ordinal.is_none() {
                    let key = node.identity.key.clone();
                    tree.set_key(id, key).expect("mounted node");
                }
                id
            };
            node.state = tree.pseudo_state(id);
            let old = self.nodes.insert(id, node);
            let node = &mut self.nodes[id];
            let changed = old.is_none_or(|old| {
                node.effects = old.effects;
                if !reset {
                    node.active = old.active;
                    node.forced = old.forced;
                }
                node.state = node.forced.unwrap_or(node.state);
                let retagged = old.tag != node.tag;
                if retagged {
                    self.changes.borrow_mut().changed(id);
                }
                reset
                    || retagged
                    || old.props != node.props
                    || old.state != node.state
                    || old.max_string_bytes != node.max_string_bytes
            });
            if changed {
                let seeds = &mut item.seeds;
                refresh_node(
                    tree,
                    store,
                    id,
                    node,
                    &self.changes,
                    spawned || reset,
                    seeds,
                );
            }
            let mut semantics = tree.authored_semantics(id).cloned().unwrap_or_default();
            semantics.source_span = Some(node.span);
            if let Some(required) = item.confirmation {
                semantics
                    .flags
                    .set(SemanticsFlags::CONFIRM_REQUIRED, required);
            }
            tree.set_semantics(id, Some(semantics));
            tree.set_event_actions(id, &item.actions);
            tree.set_write_bindings(id, &node.writes);
            self.reconcile(tree, store, id, item.children, reset, resets);
            next.push(id);
        }
        for id in old.into_iter().filter(|id| *id != NodeId::default()) {
            self.remove(tree, store, id);
        }
        if has_external {
            let authored = |id| self.nodes.contains_key(id);
            let children = tree.children(parent).iter().copied();
            if self.is_host_container(parent) {
                let mut updated = next.into_iter();
                next = children
                    .map(|id| {
                        if authored(id) {
                            updated.next().expect("authored child")
                        } else {
                            id
                        }
                    })
                    .collect();
            } else {
                next.extend(children.filter(|&id| !authored(id)));
            }
        }
        tree.reorder_children(parent, &next)
            .expect("mounted children");
    }
    fn remove(&mut self, tree: &mut UiTree, store: &mut DataStore, root: NodeId) {
        let mut changes = self.changes.borrow_mut();
        let mut nodes: SmallVec<[NodeId; 16]> = smallvec![root];
        while let Some(id) = nodes.pop() {
            nodes.extend_from_slice(tree.children(id));
            if let Some(node) = self.nodes.remove(id) {
                changes.remove(id, node.host_container);
            }
            store.unsubscribe_node(tree.id(), id);
        }
        tree.remove_subtree(root);
    }
}

fn validate_flow_keys(nodes: &[Node]) -> Result<()> {
    let mut keys = FxHashSet::default();
    for node in nodes.iter().filter(|node| is_flow(&node.tag)) {
        if let Some(key) = node.key() {
            node.span
                .ensure(keys.insert(key), "duplicate sibling flow id")?;
        }
    }
    Ok(())
}

accessors! {
    /// Mounts a template with local values and tokens scoped to `namespace`.
    pub fn mount_blueprint(tree: &mut UiTree, store: &mut DataStore, blueprint: UiBlueprint,
        template: &str, namespace: Option<MountId>) -> Result<MountedBlueprint> =
        mount_blueprint_with_tags(tree, store, blueprint, template, namespace, &[]);
    /// Mounts a template and validates registered third-party tags on mount and source reload.
    pub fn mount_blueprint_with_tags(tree: &mut UiTree, store: &mut DataStore, blueprint: UiBlueprint,
        template: &str, namespace: Option<MountId>, custom_tags: &[CustomTagSpec]) -> Result<MountedBlueprint> =
        mount_internal(tree, store, Arc::new(blueprint), template, namespace, custom_tags, None).map_err(Into::into);
    /// Applies a validated source change in place, preserving surviving node identities.
    pub fn patch_blueprint(tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
        blueprint: UiBlueprint) -> Result<()> =
        patch_draft(tree, store, mounted, Arc::new(blueprint), None, &FxHashSet::default()).map_err(Into::into);
}

accessors! {
    pub(crate) fn mount_internal(tree: &mut UiTree, store: &mut DataStore, source: Arc<UiBlueprint>,
        template: &str, namespace: Option<MountId>, custom_tags: &[CustomTagSpec], sandbox: Option<Sandbox>) -> Checked<MountedBlueprint> = {
        let owner = next_id();
        let mut mounted = MountedBlueprint {
            tree: tree.id(), store: store.id(), root: NodeId::default(), template: template.into(),
            namespace: namespace.unwrap_or_else(|| MountId(format_smolstr!("fret.mount.{owner}"))),
            program: Program { custom_tags: custom_tags.to_vec(), ..Program::default() },
            nodes: SparseSecondaryMap::new(), changes: Rc::new(RefCell::new(MountChanges { owner, ..Default::default() })), themes: ThemeStack::new(),
            tokens: FxHashSet::default(), scoped_tokens: FxHashSet::default(), definitions: Definitions::default(), watched: FxHashSet::default(),
            unmounted: false,
        };
        patch_draft(tree, store, &mut mounted, source, sandbox, &FxHashSet::default())?;
        Ok(mounted)
    };
    pub(crate) fn patch_draft(tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
        source: Arc<UiBlueprint>, sandbox: Option<Sandbox>, writes: &FxHashSet<SmolStr>) -> Checked<()> = {
        mounted.check_owner(tree, store)?;
        mounted.ensure_mounted()?;
        let sandbox = mounted.sandbox().cloned().or(sandbox);
        if let Some(sandbox) = &sandbox { sandbox.validate(&source, store, &mounted.template)?; }
        let program = Program::compile(source, &mounted.program.custom_tags, sandbox)?;
        mounted.apply(tree, store, Some((program, writes)), None).map(|_| ())
    };
    fn prop_name<'a>(tag: &str, name: &'a str) -> (&'a str, bool) =
        (canonical_property(tag, name), name.starts_with("bind:"));
    pub(crate) fn is_flow(tag: &str) -> bool = matches!(tag, "if" | "for" | "slot" | "use");
    fn text_tag(tag: &str) -> bool = matches!(tag, "text" | "button" | "text_input" | "text-input");
    /// Returns the property name used by the cascade and write bindings.
    pub fn canonical_property<'a>(tag: &str, property: &'a str) -> &'a str = match property.strip_prefix("bind:").unwrap_or(property) {
        "bg" => "background",
        "color" => "text-color",
        "align" => "align-items",
        "text" | "label" if text_tag(tag) => "value",
        "atlas" => "texture",
        name => name,
    };
}
accessors! {
fn kind(tag: &str) -> NodeKind = {
    use NodeKind::*;
    match tag {
        tag if text_tag(tag) => Text(SmolStr::default()),
        "sprite" | "nine_slice" => Sprite { texture: Default::default(), uv: UvRect::FULL, nine_slice: None },
        "viewport" => Viewport { texture: Default::default(), uv: UvRect::FULL, interactive: false },
        "custom" => Custom { material: Default::default() },
        _ => Box,
    }
};
}
fn refresh_node(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    changes: &Rc<RefCell<MountChanges>>,
    initialize: bool,
    seeds: &mut [Option<UiValue>],
) {
    let tag = node.tag.as_str();
    let mut kind = kind(tag);
    let is_text = matches!(kind, NodeKind::Text(_));
    let focusable =
        matches!(tag, "toggle" | "dropdown" | "drag_number") || tag != "text" && is_text;
    let mut style = NodeStyle {
        focusable,
        overflow: if matches!(tag, "scroll_view" | "scroll-view") {
            Overflow::Scroll
        } else {
            Overflow::Visible
        },
        ..NodeStyle::default()
    };
    let mut text = TextStyle {
        direction: TextDirection::Inherit,
        ..Default::default()
    };
    let editing = tree.is_text_editing(id);
    let mut effects = Effects::default();
    let mut edges_resolved = FxHashMap::default();
    let max_bytes = node.max_string_bytes.unwrap_or(usize::MAX);
    let mut ordinary = SmallVec::<[_; 8]>::new();
    for (index, Property(name, prop, _, _)) in node.properties() {
        let name = name.as_str();
        let seed = seeds.get_mut(index).and_then(Option::take);
        if let PropertyValue::Declaration(_, effect) = prop {
            effects.apply(effect);
        } else if let Some((group, sides)) = edges(name) {
            let incoming = prop.resolve(store, false, seed, max_bytes);
            let shorthand = name == group;
            let applicable = sides
                .iter()
                .enumerate()
                .filter(|(_, side)| shorthand || name == **side);
            for (index, &side) in applicable {
                let physical = index >= 4;
                let default = if physical || group == "inset" {
                    Null
                } else {
                    I64(0)
                };
                cascade_edge(
                    edges_resolved.entry(side).or_insert((default, None)),
                    &incoming,
                    shorthand && physical,
                );
            }
        } else {
            ordinary.retain(|(key, _, _)| *key != name);
            ordinary.push((name, prop, seed));
        }
    }
    effects.finish();
    let empty = Effects::default();
    let old_effects = node.effects.as_deref().unwrap_or(&empty);
    let animation_changed =
        old_effects.animation != effects.animation || initialize && effects.animation.is_some();
    let effects_changed = *old_effects != effects;
    effects.set_cues(tree, id, old_effects);
    let transitions = if initialize { &empty } else { &effects };
    transitions.set_transitions(tree, id, old_effects);
    if initialize && old_effects.animation.is_some() {
        tree.set_animation(id, None);
    }
    let mut bindings = SmallVec::<[_; 2]>::new();
    let mut values = ActiveProps::new();
    let resolved = ordinary.into_iter().rev().map(|(name, prop, seed)| {
        (
            name,
            prop.resolve(store, name == "value" && editing, seed, max_bytes),
        )
    });
    for (name, (value, expr)) in resolved.chain(edges_resolved) {
        kind.apply_property(name, &value);
        style.apply_property(name, &value);
        text.apply_property(name, &value);
        if let Some(expr) = expr {
            bindings.push((name.into(), expr, Some(value.clone())));
        }
        values.push((name.into(), value));
    }
    values.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    if !animation_changed && let Some(current) = tree.style(id) {
        effects.preserve_animation_style(&mut style, current);
    }
    let is_text = matches!(kind, NodeKind::Text(_));
    if editing && !is_text {
        tree.cancel_text_editing(id);
    }
    if !is_text || !editing {
        tree.set_kind(id, kind).expect("mounted node");
    }
    tree.set_style(id, style).expect("mounted node");
    if is_text {
        tree.set_text_style(id, text).expect("mounted node");
        tree.set_text_input(id, matches!(tag, "text_input" | "text-input"));
    }
    let active = changes.borrow();
    let disabled = find_prop(&values, "disabled");
    if disabled.is_some() || find_prop(active.props(id), "disabled").is_some() {
        tree.apply_property(id, "disabled", disabled.unwrap_or(&Null));
    }
    for &(name, property) in TRANSFORM_PROPERTIES {
        if !animation_changed && effects.animates(property) {
            continue;
        }
        let (old, value) = (find_prop(active.props(id), name), find_prop(&values, name));
        if old != value || animation_changed && old_effects.animates(property) {
            tree.apply_property(id, name, value.unwrap_or(&Null));
        }
    }
    drop(active);
    if initialize {
        // Initialize newly mounted nodes at their authored values before enabling transitions.
        effects.set_transitions(tree, id, &empty);
    }
    if animation_changed {
        tree.set_animation(id, effects.animation.as_deref().cloned());
    }
    changes.borrow_mut().replace(id, values, effects_changed);
    tree.set_action_string_limit(id, node.max_string_bytes);
    store.replace_owned_bindings(
        tree,
        id,
        bindings,
        Some((changes, node.max_string_bytes)),
        |name| MotionProperty::from_name(name).is_some_and(|p| effects.animates(p)),
    );
    if effects_changed {
        node.effects = (effects != empty).then(|| Box::new(effects));
    }
}

accessors! {
    fn find_prop<'a>(props: &'a [(SmolStr, UiValue)], name: &str) -> Option<&'a UiValue> =
        props.iter().find_map(|(prop, value)| (prop == name).then_some(value));
}
