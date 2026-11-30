use std::sync::Arc;

use fret_core::text::TextEditConfig;
use fret_core::{PseudoState, WriteBinding};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::semantics::SemanticProperty;
use super::style::{Rule, Theme, coerce_kind, parse_literal, prop_name, text_input_multiline};
use super::{
    CustomTagSpec, Desired, Identity, MountedNode, Program, Property, PropertyValue, Template,
    WriteBindings, canonical_property, is_flow,
};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, PropExpr, SourceSpan as Span,
    SpanCheck, UiBlueprint, commit_policy, edges, fail, invalid, path_head, typed_property,
    use_argument,
};
use crate::expr::CompiledExpr as Expr;
use crate::macros::accessors;
use crate::motion;
use crate::motion::Effect;
use crate::sandbox::{Checked, Sandbox, SandboxLimit};
use crate::store::{Computed, DataStore, Definitions, Extern};
use crate::value::{
    MountId, PathId, PathOrigin, PathPrivacy, UiValue, ValueKey, ValueKind, is_system_token,
    token_path,
};
use PropExpr::{Asset, Compiled, Literal, Token};
use UiValue::{Bool, List, Null, Object};

type Locals = SmallVec<[SmolStr; 4]>;
type TagSpec = Option<CustomTagSpec>;

impl Node {
    fn text_selectable(&self) -> Result<bool> {
        if self.tag != "text" {
            return Ok(false);
        }
        let mut selectable = false;
        for entry in self.entries.iter() {
            match (entry.field(), &entry.value) {
                ("selectable", Literal(Bool(value))) => selectable = *value,
                ("selectable" | "bind:selectable", _) => {
                    return fail(entry.span, "`selectable` requires a literal boolean");
                }
                _ => {}
            }
        }
        Ok(selectable)
    }

    fn text_edit_config(&self) -> Result<Option<TextEditConfig>> {
        let Some(multiline) = text_input_multiline(&self.tag) else {
            return Ok(None);
        };
        let mut config = TextEditConfig::default().with(|config| config.multiline = multiline);
        for entry in self.entries.iter() {
            let (name, bound) = prop_name(&self.tag, entry.field());
            let option = match name {
                "multiline" => &mut config.multiline,
                "primary-enter-submit" => &mut config.submit_on_primary_enter,
                _ => continue,
            };
            match (bound, &entry.value) {
                (false, Literal(Bool(value))) => *option = *value,
                _ => return fail(entry.span, format!("`{name}` requires a literal boolean")),
            }
        }
        Ok(Some(config))
    }
}

impl Program {
    pub(super) fn compile(
        source: Arc<UiBlueprint>,
        template: &str,
        store: &DataStore,
        custom_tags: &[CustomTagSpec],
        sandbox: Option<Sandbox>,
    ) -> Checked<Self> {
        if let Some(sandbox) = &sandbox {
            sandbox.validate(&source, store, template)?;
        }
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
        pub(super) fn template(&self, name: &str, span: Span) -> Result<&[Node]> = match self.templates.get(name) {
            Some(Template::Compiled(body)) => Ok(body), _ => fail(span, format!("unknown template `{name}`")),
        };
        pub(super) fn rules<'a>(&'a self, names: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a Rule> =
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
        node.text_selectable()?;
        node.text_edit_config()?;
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
        pub(super) fn install_tokens(&self, names: &[SmolStr], store: &mut DataStore, namespace: &MountId, previous: &FxHashSet<PathId>) -> Checked<FxHashSet<PathId>> = {
            let mut active: FxHashMap<_, _> = self.base.token_entries().collect();
            for name in names {
                active.extend(self.theme(name, Span::default())?.token_entries());
            }
            let mut seen = FxHashSet::default();
            for (&name, &entry) in &active {
                let path = self.intern(store, Some(namespace), name, PathOrigin::Token, entry.span)?;
                let _ = store.set(path, self.resolve_token(entry, |name| active.get(name).copied())?);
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

#[derive(Debug, Default)]
pub(super) struct Scope<'a> {
    outer: Option<&'a Self>,
    group: SmolStr,
    theme: Option<&'a str>,
    row_key: Option<&'a ValueKey>,
    link_scope: usize,
    positional: bool,
    locals: &'a [(&'a str, Expr)],
    slots: Option<(&'a Self, &'a [Node])>,
}
impl<'a> Scope<'a> {
    accessors! {
        fn child(&'a self, group: SmolStr) -> Self = Self {
            outer: Some(self), group, theme: self.theme, slots: self.slots, positional: self.positional,
            link_scope: self.link_scope, ..Self::default()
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
pub(super) struct Expansion<'a> {
    pub(super) program: &'a Program,
    pub(super) store: &'a mut DataStore,
    pub(super) namespace: &'a MountId,
    pub(super) themes: &'a [SmolStr],
    pub(super) watched: FxHashSet<PathId>,
    pub(super) scoped_tokens: FxHashSet<PathId>,
    pub(super) visits: usize,
    pub(super) bindings: usize,
    pub(super) link_scope: usize,
    pub(super) has_links: bool,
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
                let _ = self.store.set(id, self.program.scoped_token(theme, self.themes, path)?);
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
        fn new_link_scope(&mut self) -> usize = {
            self.link_scope += 1;
            self.link_scope
        };
        fn evaluate(&mut self, expr: &Expr, span: Span) -> Checked<UiValue> = {
            let max_bytes = self.program.string_limit().unwrap_or(usize::MAX);
            self.store.evaluate(expr, max_bytes).map_err(|_| SandboxLimit::StringBytes.issue(max_bytes, span))
        };
        pub(super) fn install(&mut self, previous: &Definitions, writes: &FxHashSet<SmolStr>) -> Checked<Definitions> = {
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
                if let Some(value) = entry.literal() { let _ = self.store.set(path, value); return false; }
                true
            });
            for (path, entry, _) in defaults {
                self.store.settle(Some(&next.computed))?;
                let expr = self.bind(&scope, entry)?;
                let value = self.evaluate(&expr, entry.span)?;
                let _ = self.store.set(path, value);
            }
            Ok(next)
        };
        fn read(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<UiValue> = {
            let expr = self.bind(scope, entry)?;
            self.watched.extend(expr.dependencies());
            self.evaluate(&expr, entry.span)
        };
        pub(super) fn children(&mut self, scope: &Scope<'_>, nodes: &[Node], depth: usize) -> Checked<Vec<Desired>> = {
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
                    child.link_scope = self.new_link_scope();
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
                link_scope: self.new_link_scope(),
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
        let text_selectable = node.text_selectable()?;
        let text_edit = node.text_edit_config()?;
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
            ) || text_edit.is_some() && matches!(field, "multiline" | "primary-enter-submit")
                || node.tag == "text" && field == "selectable"
            {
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
                actions.push((fret_core::EventKind::named(event), id));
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
        let has_links = props.iter().any(|Property(name, ..)| {
            SemanticProperty::RELATIONS
                .iter()
                .any(|field| name == field.name())
        });
        self.has_links |= has_links;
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
                text_edit,
                text_selectable,
                max_string_bytes,
                writes,
                host_container: node.tag == "host_slot" || spec.is_some(),
            },
            actions,
            confirmation,
            seeds,
            children: self.children(scope, &node.children, depth + 1)?,
            positional: scope.positional,
            link_scope: scope.link_scope,
            explicit_id: node.text("id").is_some_and(|id| !id.is_empty()),
            has_links,
        })
    }
    accessors! {
        fn check_edge_bindings(&mut self, props: &[Property]) -> Checked<()> = {
            let mut cost: FxHashMap<&str, (usize, usize)> = FxHashMap::default();
            for Property(name, value, _, span) in props {
                let PropertyValue::Bound(expr) = value else { continue; };
                let span = span.unwrap_or_default();
                if name == "overflow" { self.count_binding(span)?; }
                let Some((group, sides)) = edges(name) else { continue; };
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
                None if matches!(name, "min-width" | "max-width" | "min-height" | "max-height" | "line-height" | "letter-spacing")
                    || !matches!(entry.value, Literal(_)) && typed_property(name) => parse_literal(&value).unwrap_or(value),
                None => value,
            };
            Ok(PropertyValue::Literal(value))
        };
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
