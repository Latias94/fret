//! Compiles declarative UI and reconciles edits against the live tree.
//!
//! Style blocks accept `transition bg "180ms" ease-out` and
//! `animation pulse "1s" linear loop=#true essential=#false`. Keyframes use literal paint
//! values at normalized offsets, for example `keyframes pulse { at 0.0 { opacity 0; }; }`.
//! Curves also accept `cubic-bezier 0.25 0.1 0.25 1`, `spring 0.5 0.8`, or `steps 4 end`.
//! A cue can be declared as `cue-click "audio/click.ogg" haptic=light` in a style or as
//! `cue-click="audio/click.ogg" haptic=light` on an element. `#null` clears a cue or animation.

use crate::blueprint::{
    BlueprintEntry, BlueprintError, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, invalid,
    literal_string, namespace_segment, path_head, typed_property, use_argument, walk_nodes,
};
use crate::expr::CompiledExpr;
use crate::motion::{self, Effect, Effects, Keyframes, TRANSFORM_PROPERTIES};
use crate::store::{DataStore, FlushStats};
use crate::value::{
    MountId, PathId, PathInterner, PathOrigin, UiValue, ValueKey, ValueKind, is_system_token,
    token_path,
};
use fret_core::layout::{Overflow, ViewportMetrics};
use fret_core::text::{TextDirection, TextStyle};
use fret_core::{
    ActionId, CommitPolicy, NodeId, NodeKind, NodeStyle, PseudoState, UiTree, WriteBinding,
};
use fret_render::{MaterialId, TextureId, UvRect};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SecondaryMap;
use smallvec::{SmallVec, smallvec};
use smol_str::{SmolStr, format_smolstr};
use std::{cell::RefCell, rc::Rc, sync::Arc};

type Result<T> = std::result::Result<T, BlueprintError>;
type ThemeStack = SmallVec<[SmolStr; 4]>;
type Specificity = (usize, usize, bool, u32);
type Tokens = FxHashMap<SmolStr, BlueprintEntry>;
type Watches = FxHashMap<PathId, u64>;
#[derive(Debug)]
struct Selector {
    tag: SmolStr,
    parts: Vec<(bool, SmolStr)>,
    states: PseudoState,
    specificity: Specificity,
}
impl Selector {
    fn parse(selector: &str, span: SourceSpan) -> Result<Self> {
        let malformed = || invalid(span, format!("invalid style selector `{selector}`"));
        let mut terms = selector.split(':');
        let base = terms.next().unwrap_or_default();
        let mut states = PseudoState::empty();
        for term in terms {
            states |= match term {
                "hover" => PseudoState::HOVERED,
                "active" => PseudoState::ACTIVE,
                "focus" => PseudoState::FOCUSED,
                "focus-visible" => PseudoState::FOCUS_VISIBLE,
                "disabled" => PseudoState::DISABLED,
                "drag-over" => PseudoState::DRAG_OVER,
                _ => return Err(malformed()),
            };
        }
        let (tag, mut suffix) = base.split_at(base.find(['.', '#']).unwrap_or(base.len()));
        let tag = if tag == "*" { "" } else { tag };
        if !tag.is_empty() && !namespace_segment(tag) || selector.is_empty() {
            return Err(malformed());
        }
        let mut parts = Vec::new();
        let mut ids = 0;
        while let Some((marker, rest)) = suffix.split_at_checked(1) {
            let (name, tail) = rest.split_at(rest.find(['.', '#']).unwrap_or(rest.len()));
            if !namespace_segment(name) {
                return Err(malformed());
            }
            let is_id = marker == "#";
            ids += usize::from(is_id);
            parts.push((is_id, name.into()));
            suffix = tail;
        }
        let specificity = (
            ids,
            parts.len() - ids,
            !tag.is_empty(),
            states.bits().count_ones(),
        );
        Ok(Self {
            tag: tag.into(),
            parts,
            states,
            specificity,
        })
    }
    fn matches(&self, tag: &str, classes: &str, id: Option<&str>) -> bool {
        (self.tag.is_empty() || self.tag == tag)
            && self.parts.iter().all(|(is_id, name)| match is_id {
                true => id == Some(name),
                false => classes.split_whitespace().any(|class| name == class),
            })
    }
}
fn compile_node(
    source: &UiBlueprint,
    symbols: &mut PathInterner,
    node: &mut BlueprintNode,
) -> Result<()> {
    let fallback = node.text("fallback").map(SmolStr::new);
    for entry in Arc::make_mut(&mut node.entries) {
        if let PropExpr::Asset(uri) = &mut entry.value {
            *uri = source.asset_uri(entry.span.file_id, uri);
        } else if !matches!(entry.value, PropExpr::Token(_))
            && let Some(mut expr) = entry.compile(|path| symbols.intern(path))?
        {
            expr.set_fallback(fallback.as_deref());
            entry.value = PropExpr::Compiled(Arc::new(expr));
        }
    }
    for child in &mut node.children {
        compile_node(source, symbols, child)?;
    }
    Ok(())
}
#[derive(Debug)]
struct Rule {
    selector: Selector,
    file: u32,
    properties: Vec<(BlueprintNode, Option<Effect>)>,
}
#[derive(Debug, Default)]
struct Theme {
    rules: Vec<Rule>,
    tokens: Tokens,
}
impl Theme {
    fn add(
        &mut self,
        source: &UiBlueprint,
        node: BlueprintNode,
        keyframes: &Keyframes,
    ) -> Result<()> {
        if node.tag == "style" {
            let selector = Selector::parse(node.name()?, node.span)?;
            let properties = node
                .children
                .into_iter()
                .map(|node| {
                    let effect = Effect::style(&node, source, keyframes)?;
                    Ok((node, effect))
                })
                .collect::<Result<_>>()?;
            self.rules.push(Rule {
                selector,
                file: node.span.file_id,
                properties,
            });
            Ok(())
        } else {
            collect_tokens(source, &node, &mut self.tokens)
        }
    }
}
#[derive(Debug, Default)]
struct Program {
    source: UiBlueprint,
    symbols: PathInterner,
    templates: FxHashMap<SmolStr, Vec<BlueprintNode>>,
    base: Theme,
    themes: FxHashMap<SmolStr, Theme>,
    local: FxHashMap<SmolStr, bool>,
    definitions: Vec<(SmolStr, BlueprintEntry)>,
    externs: FxHashMap<SmolStr, (ValueKind, bool, SourceSpan)>,
    actions: FxHashSet<SmolStr>,
}
impl Program {
    fn compile(mut source: UiBlueprint, custom_tags: &[CustomTagSpec]) -> Result<Self> {
        let mut program = Self::default();
        let keyframes = motion::keyframes(&source)?;
        for mut node in std::mem::take(&mut source.declarations) {
            compile_node(&source, &mut program.symbols, &mut node)?;
            let qualify = || source.qualified(&node).map(SmolStr::from);
            match node.tag.as_str() {
                "template" => {
                    let name = qualify()?;
                    if program.templates.insert(name, node.children).is_some() {
                        return Err(invalid(node.span, "duplicate template"));
                    }
                }
                "style" | "tokens" => program.base.add(&source, node, &keyframes)?,
                "theme" => {
                    let target = program.themes.entry(qualify()?).or_default();
                    for child in node.children {
                        target.add(&source, child, &keyframes)?;
                    }
                }
                "state" | "computed" => {
                    let path = qualify()?;
                    let computed = node.tag == "computed";
                    if program.local.insert(path.clone(), computed).is_some()
                        || token_path(node.name()?)
                    {
                        return Err(invalid(node.span, "duplicate or reserved declaration"));
                    }
                    let entry = node.require_arg(1)?;
                    if computed && matches!(entry.value, PropExpr::Literal(_) | PropExpr::Asset(_))
                    {
                        return Err(invalid(entry.span, "expected a computed expression"));
                    }
                    program.definitions.push((path, entry.clone()));
                }
                "extern" => {
                    let entry = node.require_arg(1)?;
                    let kind = entry
                        .as_str()
                        .and_then(ValueKind::named)
                        .ok_or_else(|| invalid(entry.span, "unknown extern value kind"))?;
                    let read_only = node
                        .prop("read-only")
                        .is_some_and(|entry| entry.value == PropExpr::Literal(UiValue::Bool(true)));
                    program
                        .externs
                        .insert(node.name()?.into(), (kind, read_only, node.span));
                }
                "action" => {
                    program.actions.insert(node.name()?.into());
                }
                "import" | "keyframes" => {}
                _ => return Err(invalid(node.span, "unknown top-level declaration")),
            }
        }
        program.source = source;
        let mut visited = FxHashMap::default();
        for template in program.templates.keys() {
            program.check_template(template, SourceSpan::default(), custom_tags, &mut visited)?;
        }
        Ok(program)
    }
    fn template(&self, name: &str, span: SourceSpan) -> Result<&[BlueprintNode]> {
        self.templates
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| invalid(span, format!("unknown template `{name}`")))
    }
    fn check_template(
        &self,
        name: &str,
        span: SourceSpan,
        custom_tags: &[CustomTagSpec],
        visited: &mut FxHashMap<SmolStr, bool>,
    ) -> Result<()> {
        match visited.get(name) {
            Some(true) => return Ok(()),
            Some(false) => return Err(invalid(span, format!("template cycle through `{name}`"))),
            None => visited.insert(name.into(), false),
        };
        let nodes = self.template(name, span)?;
        walk_nodes(nodes, &mut SmallVec::new(), &mut |node, vars| {
            if node.tag == "use" {
                let callee = self.source.qualified(node)?;
                self.check_template(&callee, node.require_arg(0)?.span, custom_tags, visited)?;
            }
            if let Some(spec) = custom_tags.iter().find(|spec| node.tag == spec.tag) {
                spec.validate(node)?;
            }
            for entry in node.entries.iter() {
                let property = entry.name.as_deref().unwrap_or_default();
                if property == "theme" {
                    let name = entry.as_str().unwrap_or_default();
                    let theme = self.source.canonical_name(entry.span.file_id, name);
                    if !self.themes.contains_key(theme.as_ref()) {
                        return Err(invalid(entry.span, format!("unknown theme `{theme}`")));
                    }
                } else if property.starts_with("bind:") {
                    let direct = match &entry.value {
                        PropExpr::Compiled(expr) => expr.direct_path(),
                        _ => None,
                    };
                    let path =
                        direct.ok_or_else(|| invalid(entry.span, "binding requires a path"))?;
                    let path = self.symbols.resolve(path).expect("compiled symbol");
                    if vars.contains(&path_head(path)) {
                        return Err(invalid(entry.span, "cannot bind to a loop variable"));
                    }
                } else if property.starts_with("on-") {
                    let known = entry
                        .as_str()
                        .is_some_and(|name| self.actions.contains(name));
                    if !known && !self.actions.is_empty() {
                        return Err(invalid(entry.span, "action is not declared"));
                    }
                } else if !matches!(node.tag.as_str(), "use" | "slot" | "if" | "for") {
                    if property.starts_with("cue-") {
                        Effect::cue(property, entry, node.prop("haptic"))?;
                    } else if matches!(property, "transition" | "animation") {
                        return Err(invalid(
                            entry.span,
                            "motion declarations belong in style blocks",
                        ));
                    }
                }
            }
            Ok(())
        })?;
        visited.insert(name.into(), true);
        Ok(())
    }
    fn bind(
        &self,
        store: &mut DataStore,
        config: &MountConfig,
        scope: &Scope<'_>,
        entry: &BlueprintEntry,
    ) -> CompiledExpr {
        let file = entry.span.file_id;
        let mut path =
            |name| CompiledExpr::Direct(self.path(store, config, file, name, scope.theme));
        match &entry.value {
            PropExpr::Compiled(expr) => expr.substitute(&mut |id| {
                let symbol = self.symbols.resolve(id).expect("compiled symbol");
                if !token_path(symbol)
                    && let Some(local) = scope.lookup(symbol)
                {
                    return local;
                }
                path(symbol)
            }),
            PropExpr::Token(token) => path(token),
            _ => CompiledExpr::literal(literal(entry).expect("compiled literal")),
        }
    }
    fn install(&self, store: &mut DataStore, config: &MountConfig) -> Result<FxHashSet<PathId>> {
        for (name, &(kind, _, span)) in &self.externs {
            if let Some(value) = store.find_path(name).and_then(|id| store.get(id))
                && *value != UiValue::Null
                && ValueKind::from(value) != kind
            {
                return Err(invalid(
                    span,
                    format!("host path `{name}` must contain {kind:?}"),
                ));
            }
        }
        let scope = Scope::default();
        let mut definitions = Vec::new();
        let mut defaults = Vec::new();
        let mut span = None;
        for (name, entry) in &self.definitions {
            let path = config.intern(store, name, PathOrigin::Local);
            if self.local[name] {
                span.get_or_insert(entry.span);
                definitions.push((path, Some(self.bind(store, config, &scope, entry))));
            } else {
                defaults.push((path, entry));
            }
        }
        let current: FxHashSet<_> = definitions.iter().map(|(path, _)| *path).collect();
        definitions.extend(config.computed.difference(&current).map(|&id| (id, None)));
        store
            .replace_computed(definitions)
            .map_err(|error| invalid(span.unwrap_or_default(), error.to_string()))?;
        defaults.retain(|(path, entry)| {
            if let Some(value) = literal(entry) {
                store.set_default(*path, value);
                return false;
            }
            !store.is_initialized(*path)
        });
        for (path, entry) in defaults {
            store.settle();
            let expr = self.bind(store, config, &scope, entry);
            let value = store.evaluate(&expr);
            store.set_default(path, value);
        }
        Ok(current)
    }
    fn path(
        &self,
        store: &mut DataStore,
        config: &MountConfig,
        file: u32,
        path: &str,
        theme: Option<&str>,
    ) -> PathId {
        if token_path(path) {
            if is_system_token(path) {
                return store.path_with_origin(path, PathOrigin::Token);
            }
            let path = self.source.canonical_token(file, path);
            return config.intern(store, &token_scope(theme, &path), PathOrigin::Token);
        }
        let local = self.source.canonical_name(file, path);
        if self.local.contains_key(local.as_ref()) {
            return config.intern(store, &local, PathOrigin::Local);
        }
        store.path(path)
    }
    fn theme_tokens(&self, themes: &[SmolStr]) -> Result<FxHashMap<SmolStr, UiValue>> {
        let mut active = self.base.tokens.clone();
        for theme in themes {
            let theme = self.themes.get(theme).ok_or_else(|| {
                invalid(SourceSpan::default(), format!("unknown theme `{theme}`"))
            })?;
            active.extend(theme.tokens.clone());
        }
        let mut values = FxHashMap::default();
        let mut resolve = |theme: Option<&str>, entries: &Tokens| {
            for (key, mut entry) in entries {
                for hop in 0..=entries.len() {
                    let PropExpr::Token(token) = &entry.value else {
                        break;
                    };
                    if hop == entries.len() {
                        return Err(invalid(entry.span, "theme token dependency cycle"));
                    }
                    let token = self.source.canonical_token(entry.span.file_id, token);
                    entry = entries.get(token.as_ref()).ok_or_else(|| {
                        invalid(entry.span, format!("unknown theme token `{token}`"))
                    })?;
                }
                let value = literal(entry)
                    .ok_or_else(|| invalid(entry.span, "expected a token literal"))?;
                values.insert(token_scope(theme, key), value);
            }
            Ok(())
        };
        resolve(None, &active)?;
        for (name, theme) in &self.themes {
            let mut scoped = active.clone();
            scoped.extend(theme.tokens.clone());
            resolve(Some(name), &scoped)?;
        }
        Ok(values)
    }
}
fn token_scope(theme: Option<&str>, token: &str) -> SmolStr {
    match theme {
        Some(theme) => format_smolstr!("$theme::{theme}::{token}"),
        None => token.into(),
    }
}
fn literal(entry: &BlueprintEntry) -> Option<UiValue> {
    match &entry.value {
        PropExpr::Literal(value) => Some(value.clone()),
        PropExpr::Asset(uri) => Some(UiValue::Str(uri.as_str().into())),
        _ => None,
    }
}

fn collect_tokens(blueprint: &UiBlueprint, node: &BlueprintNode, out: &mut Tokens) -> Result<()> {
    if node.tag == "tokens" {
        return node
            .children
            .iter()
            .try_for_each(|child| collect_tokens(blueprint, child, out));
    }
    let entry = node.require_arg(0)?;
    let tag = node.tag.strip_prefix('$').unwrap_or(&node.tag);
    let name = format_smolstr!("${tag}");
    if is_system_token(&name) {
        return Err(invalid(node.span, "system tokens are read-only"));
    }
    let name = blueprint.canonical_token(node.span.file_id, &name);
    out.insert(name.into(), entry.clone());
    Ok(())
}

/// Publishes the host's viewport and breakpoint. Reduced motion is mirrored from the tree.
pub fn set_environment(store: &mut DataStore, view: ViewportMetrics, breakpoint: &str) {
    let number = |value: f32| UiValue::F64(value.into());
    for (name, value) in [
        ("$env.vw", number(view.size.0)),
        ("$env.vh", number(view.size.1)),
        ("$env.safe-top", number(view.safe_area.top)),
        ("$env.safe-right", number(view.safe_area.right)),
        ("$env.safe-bottom", number(view.safe_area.bottom)),
        ("$env.safe-left", number(view.safe_area.left)),
        ("$env.bp", UiValue::Str(breakpoint.into())),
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
    locals: &'a [(&'a str, CompiledExpr)],
    slots: Option<(&'a Self, &'a [BlueprintNode])>,
}
impl<'a> Scope<'a> {
    fn child(&'a self, group: SmolStr) -> Self {
        Self {
            outer: Some(self),
            group,
            theme: self.theme,
            slots: self.slots,
            ..Self::default()
        }
    }
    fn lookup(&self, path: &str) -> Option<CompiledExpr> {
        let (head, fields) = path.split_once('.').unwrap_or((path, ""));
        if let Some((_, value)) = self.locals.iter().rfind(|(name, _)| *name == head) {
            return Some(if fields.is_empty() {
                value.clone()
            } else {
                value.project(fields)
            });
        }
        self.outer.and_then(|outer| outer.lookup(path))
    }
    fn project_slot(&self, name: &str) -> Option<(&'a Self, &'a [BlueprintNode])> {
        let (caller, nodes) = self.slots?;
        let mut slots = nodes.iter().filter(|node| node.tag == "slot").peekable();
        if slots.peek().is_some() {
            let slot = slots.find(|node| node.name().ok() == Some(name))?;
            return Some((caller, &slot.children));
        }
        (name == "default" && !nodes.is_empty()).then_some((caller, nodes))
    }
}
#[derive(Debug, PartialEq)]
enum PropertyValue {
    Literal(UiValue),
    Bound(Arc<CompiledExpr>),
    Declaration(Arc<[BlueprintEntry]>, Effect),
}
impl PropertyValue {
    fn resolve(&self, store: &mut DataStore, deferred: bool) -> Option<ResolvedProperty> {
        Some(match self {
            Self::Literal(value) => {
                let expr = deferred.then(|| Arc::new(CompiledExpr::literal(value.clone())));
                (value.clone(), expr)
            }
            Self::Bound(expr) => (store.evaluate(expr), Some(expr.clone())),
            Self::Declaration(..) => return None,
        })
    }
}
type ResolvedProperty = (UiValue, Option<Arc<CompiledExpr>>);
#[derive(Debug, PartialEq)]
struct Property(SmolStr, PropertyValue, PseudoState);
#[derive(Debug, PartialEq, Eq, Hash, Clone)]
struct Identity {
    group: SmolStr,
    key: SmolStr,
    ordinal: Option<usize>,
}
#[derive(Debug)]
struct MountedNode {
    identity: Identity,
    tag: SmolStr,
    span: SourceSpan,
    props: Vec<Property>,
    state: PseudoState,
    active: Vec<Property>,
    effects: Option<Box<Effects>>,
}
struct Desired {
    node: MountedNode,
    actions: SmallVec<[(SmolStr, ActionId); 2]>,
    writes: SmallVec<[(SmolStr, WriteBinding); 1]>,
    children: Vec<Self>,
}
struct Expansion<'a> {
    program: &'a Program,
    store: &'a mut DataStore,
    config: &'a MountConfig,
    themes: &'a ThemeStack,
    watched: Watches,
}
impl Expansion<'_> {
    fn bind(&mut self, scope: &Scope<'_>, entry: &BlueprintEntry) -> CompiledExpr {
        self.program.bind(self.store, self.config, scope, entry)
    }
    fn read(&mut self, scope: &Scope<'_>, entry: &BlueprintEntry) -> UiValue {
        let expr = self.bind(scope, entry);
        let revisions = expr
            .dependencies()
            .map(|path| (path, self.store.revision(path).unwrap_or(0)));
        self.watched.extend(revisions);
        self.store.evaluate(&expr)
    }
    fn expand(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[BlueprintNode],
        out: &mut Vec<Desired>,
    ) -> Result<()> {
        let mut ordinals = FxHashMap::<&str, usize>::default();
        for node in nodes {
            let ordinal = ordinals.entry(&node.tag).or_default();
            let tag = node.tag.as_str();
            let fallback = (tag != "for").then(|| node.text("key")).flatten();
            let key = node.text("id").or(fallback);
            let identity = Identity {
                group: scope.group.clone(),
                key: key.unwrap_or(&node.tag).into(),
                ordinal: key.is_none().then_some(*ordinal),
            };
            *ordinal += 1;
            let group = match tag {
                "if" | "for" | "slot" | "use" => {
                    format_smolstr!("{}/{:?}:{:?}", scope.group, identity.key, identity.ordinal)
                }
                _ => SmolStr::default(),
            };
            let theme = node
                .text("theme")
                .map(|name| self.program.source.canonical_name(node.span.file_id, name));
            let mut child = scope.child(group);
            child.theme = theme.as_deref().or(scope.theme);
            let args;
            let children: &[BlueprintNode] = match tag {
                "if" => {
                    let entry = node.require_arg(0)?;
                    match self.read(scope, entry) {
                        UiValue::Bool(true) => &node.children,
                        UiValue::Bool(false) | UiValue::Null => continue,
                        _ => {
                            return Err(invalid(entry.span, "condition must resolve to a boolean"));
                        }
                    }
                }
                "for" => {
                    self.rows(&child, node, out)?;
                    continue;
                }
                "use" => {
                    let callee = self.program.source.qualified(node)?;
                    args = node
                        .entries
                        .iter()
                        .filter_map(|entry| Some((use_argument(entry)?, self.bind(scope, entry))))
                        .collect::<SmallVec<[_; 2]>>();
                    child.locals = &args;
                    child.outer = None;
                    child.slots = Some((scope, &node.children));
                    self.program.template(&callee, node.span)?
                }
                "slot" => match scope.project_slot(node.name()?) {
                    Some((caller, projected)) => {
                        child.outer = Some(caller);
                        child.slots = caller.slots;
                        projected
                    }
                    None => &node.children,
                },
                _ => {
                    let mut desired = self.element(&child, node, identity, key)?;
                    self.expand(&child, &node.children, &mut desired.children)?;
                    out.push(desired);
                    continue;
                }
            };
            self.expand(&child, children, out)?;
        }
        Ok(())
    }
    fn rows(
        &mut self,
        scope: &Scope<'_>,
        node: &BlueprintNode,
        out: &mut Vec<Desired>,
    ) -> Result<()> {
        let missing = || invalid(node.span, "`for` requires `in`, `item` and `key`");
        let input = node.prop("in").ok_or_else(missing)?;
        let item = node.text("item").ok_or_else(missing)?;
        let key = node.text("key").ok_or_else(missing)?;
        let rows = match self.read(scope.outer.expect("loop caller"), input) {
            UiValue::List(rows) => rows,
            UiValue::Null => return Ok(()),
            _ => return Err(invalid(input.span, "`for` requires a list value")),
        };
        let mut seen = FxHashSet::default();
        for row in rows.iter() {
            let value = match row {
                UiValue::Object(fields) => fields.get(key),
                _ => (key == "self").then_some(row),
            }
            .and_then(|value| ValueKey::try_from(value).ok())
            .filter(|value| *value != ValueKey::Null)
            .ok_or_else(|| invalid(input.span, format!("row requires a stable `{key}` key")))?;
            let group = format_smolstr!("{}/{value:?}", scope.group);
            if !seen.insert(value) {
                return Err(invalid(input.span, "duplicate row key"));
            }
            let locals = [(item, CompiledExpr::literal(row.clone()))];
            let mut child = scope.child(group);
            child.locals = &locals;
            self.expand(&child, &node.children, out)?;
        }
        Ok(())
    }
    fn element(
        &mut self,
        scope: &Scope<'_>,
        node: &BlueprintNode,
        identity: Identity,
        key: Option<&str>,
    ) -> Result<Desired> {
        let mut props = Vec::new();
        let source = &self.program.source;
        let namespace = source.namespace(node.span.file_id);
        let class = node.text("class").unwrap_or_default();
        let names = self.themes.iter().map(SmolStr::as_str).chain(scope.theme);
        let layers = names.filter_map(|name| self.program.themes.get(name));
        let base = &self.program.base.rules;
        let applies = |rule: &&Rule| {
            namespace == source.namespace(rule.file) && rule.selector.matches(&node.tag, class, key)
        };
        let mut rules: SmallVec<[_; 8]> = base
            .iter()
            .chain(layers.flat_map(|theme| &theme.rules))
            .filter(applies)
            .collect();
        rules.sort_by_key(|rule| (!rule.selector.states.is_empty(), rule.selector.specificity));
        for rule in rules {
            for (property, effect) in &rule.properties {
                let name = normalized(&node.tag, &property.tag);
                let value = if let Some(effect) = effect {
                    PropertyValue::Declaration(property.entries.clone(), effect.clone())
                } else {
                    self.property(scope, name, property.require_arg(0)?)
                };
                props.push(Property(name.into(), value, rule.selector.states));
            }
        }
        let mut actions = SmallVec::new();
        let mut writes = SmallVec::new();
        let commit = match node.text("commit") {
            Some("blur") => CommitPolicy::Blur,
            Some("enter") => CommitPolicy::Enter,
            _ => CommitPolicy::Change,
        };
        for entry in node.entries.iter() {
            let name = entry.name.as_deref().unwrap_or("value");
            if matches!(
                name,
                "class" | "id" | "key" | "commit" | "theme" | "fallback"
            ) {
                continue;
            }
            if let Some(event) = name.strip_prefix("on-") {
                let name = entry
                    .as_str()
                    .ok_or_else(|| invalid(entry.span, "expected an action"))?;
                actions.push((event.into(), self.store.action_interner_mut().intern(name)));
                continue;
            }
            let binding = name.strip_prefix("bind:");
            let prop = normalized(&node.tag, binding.unwrap_or(name));
            let value = if prop.starts_with("cue-") && binding.is_none() {
                let effect = Effect::cue(prop, entry, node.prop("haptic"))?;
                PropertyValue::Declaration(Arc::from([entry.clone()]), effect)
            } else {
                self.property(scope, prop, entry)
            };
            if binding.is_some() {
                let path = match &value {
                    PropertyValue::Bound(expr) => expr.direct_path(),
                    _ => None,
                }
                .ok_or_else(|| invalid(entry.span, "cannot bind to a scoped value"))?;
                let name = self.store.resolve_path(path).unwrap_or_default();
                let read_only = matches!(self.program.externs.get(name), Some((_, true, _)));
                if read_only || !self.store.is_writable(path) {
                    return Err(invalid(entry.span, "binding path is read-only"));
                }
                writes.push((prop.into(), WriteBinding { path, commit }));
            }
            props.push(Property(prop.into(), value, PseudoState::empty()));
        }
        Ok(Desired {
            node: MountedNode {
                identity,
                tag: node.tag.clone(),
                span: node.span,
                props,
                state: PseudoState::empty(),
                active: Vec::new(),
                effects: None,
            },
            actions,
            writes,
            children: Vec::new(),
        })
    }
    fn property(&mut self, scope: &Scope<'_>, name: &str, entry: &BlueprintEntry) -> PropertyValue {
        if matches!(name, "texture" | "material")
            && let PropExpr::Asset(uri) = &entry.value
        {
            return PropertyValue::Bound(Arc::new(CompiledExpr::Direct(
                self.store.path(uri.as_str()),
            )));
        }
        if let Some(value) = literal(entry) {
            return PropertyValue::Literal(value);
        }
        let expr = self.bind(scope, entry);
        let value = expr.constant().cloned().or_else(|| {
            expr.dependencies()
                .next()
                .is_none()
                .then(|| self.store.evaluate(&expr))
        });
        let Some(value) = value else {
            return PropertyValue::Bound(Arc::new(expr));
        };
        if typed_property(name)
            && let Some(value) = value.as_str().and_then(literal_string).flatten()
        {
            return PropertyValue::Literal(value);
        }
        PropertyValue::Literal(value)
    }
}
#[derive(Debug, Default)]
struct MountConfig {
    template: SmolStr,
    namespace: Option<MountId>,
    themes: ThemeStack,
    tokens: FxHashSet<PathId>,
    computed: FxHashSet<PathId>,
    watched: Watches,
    store_revision: u64,
    custom_tags: Vec<CustomTagSpec>,
}
impl MountConfig {
    fn intern(&self, store: &mut DataStore, path: &str, origin: PathOrigin) -> PathId {
        let scoped = self.namespace.as_ref().map(|mount| mount.qualify(path));
        store.path_with_origin(scoped.as_deref().unwrap_or(path), origin)
    }
    fn set_tokens(
        &self,
        store: &mut DataStore,
        tokens: FxHashMap<SmolStr, UiValue>,
    ) -> FxHashSet<PathId> {
        let mut seen = FxHashSet::default();
        for (name, value) in tokens {
            let id = self.intern(store, &name, PathOrigin::Token);
            store.set(id, value);
            seen.insert(id);
        }
        for id in self.tokens.difference(&seen) {
            store.set(*id, UiValue::Null);
        }
        seen
    }
    fn stage_transaction(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        program: &Program,
        replacement: Option<ThemeStack>,
        reload: bool,
    ) -> Result<Vec<Desired>> {
        let mut draft = store.draft();
        draft.sync_tree_tokens(tree);
        let language = draft.sync_localizer();
        let themes = replacement.as_ref().unwrap_or(&self.themes);
        let tokens = (reload || replacement.is_some())
            .then(|| program.theme_tokens(themes))
            .transpose()?
            .map(|values| self.set_tokens(&mut draft, values));
        let computed = reload
            .then(|| program.install(&mut draft, self))
            .transpose()?;
        draft.settle();
        let mut expansion = Expansion {
            program,
            store: &mut draft,
            config: self,
            themes,
            watched: Watches::default(),
        };
        let mut desired = Vec::new();
        let template = program.template(&self.template, SourceSpan::default())?;
        expansion.expand(&Scope::default(), template, &mut desired)?;
        validate_keys(&desired)?;
        self.watched = expansion.watched;
        if let Some(tokens) = tokens {
            self.tokens = tokens;
        }
        if let Some(computed) = computed {
            self.computed = computed;
        }
        if let Some(themes) = replacement {
            self.themes = themes;
        }
        store.publish(draft);
        self.store_revision = store.change_revision();
        if let Some((direction, locale)) = language {
            tree.set_root_language(direction, locale);
        }
        Ok(desired)
    }
}
fn validate_keys(nodes: &[Desired]) -> Result<()> {
    let mut seen = FxHashSet::default();
    for desired in nodes {
        let identity = &desired.node.identity;
        if identity.ordinal.is_none() && !seen.insert(identity) {
            return Err(invalid(desired.node.span, "duplicate sibling key"));
        }
        validate_keys(&desired.children)?;
    }
    Ok(())
}
impl MountedNode {
    fn properties(&self) -> impl DoubleEndedIterator<Item = &Property> {
        self.props
            .iter()
            .filter(|Property(_, _, states)| self.state.contains(*states))
    }
}

/// Source-level contract for an opt-in third-party tag.
#[derive(Debug, Clone, Copy)]
pub struct CustomTagSpec {
    pub tag: &'static str,
    pub props: &'static [CustomPropSpec],
}

/// The expected kind of an authored property. Required props must be supplied on the element.
/// Reactive values may change kind at runtime and should be checked by the consuming widget.
#[derive(Debug, Clone, Copy)]
pub struct CustomPropSpec {
    pub name: &'static str,
    pub kind: ValueKind,
    pub required: bool,
}

impl CustomTagSpec {
    fn validate(&self, node: &BlueprintNode) -> Result<()> {
        for property in self.props {
            let entry = node.entries.iter().rfind(|entry| {
                let name = entry.name.as_deref().unwrap_or("value");
                normalized(&node.tag, name.strip_prefix("bind:").unwrap_or(name)) == property.name
            });
            let Some(entry) = entry else {
                if property.required {
                    return Err(invalid(
                        node.span,
                        format!("`{}` requires `{}`", self.tag, property.name),
                    ));
                }
                continue;
            };
            let value = match &entry.value {
                PropExpr::Compiled(expr) => expr.constant().cloned(),
                _ => literal(entry),
            };
            if value
                .as_ref()
                .is_some_and(|value| ValueKind::from(value) != property.kind)
            {
                return Err(invalid(
                    entry.span,
                    format!(
                        "`{}` property `{}` requires {:?}",
                        self.tag, property.name, property.kind
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// Changes since the last [`MountedBlueprint::take_delta`], in node ID order.
/// A new node's initial properties are part of its spawn. Spawning and removing a node
/// between drains cancels out, and a removal supersedes pending property changes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MountDelta {
    pub spawned: Vec<NodeId>,
    pub props_changed: Vec<NodeId>,
    pub removed: Vec<NodeId>,
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Spawned,
    Properties,
    Removed,
}

type ActiveProps = SmallVec<[(SmolStr, UiValue); 2]>;

#[derive(Debug, Default)]
pub(crate) struct MountChanges {
    values: FxHashMap<NodeId, ActiveProps>,
    pending: FxHashMap<NodeId, Change>,
}
impl MountChanges {
    fn changed(&mut self, id: NodeId) {
        self.pending.entry(id).or_insert(Change::Properties);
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
    fn remove(&mut self, id: NodeId) {
        self.values.remove(&id);
        if self.pending.remove(&id) != Some(Change::Spawned) {
            self.pending.insert(id, Change::Removed);
        }
    }
}

/// The compiled source and retained node identities for one mounted template.
#[derive(Debug)]
pub struct MountedBlueprint {
    root: NodeId,
    program: Program,
    config: MountConfig,
    nodes: SecondaryMap<NodeId, MountedNode>,
    changes: Rc<RefCell<MountChanges>>,
}
impl MountedBlueprint {
    pub fn root(&self) -> NodeId {
        self.root
    }
    pub fn source_span(&self, id: NodeId) -> Option<SourceSpan> {
        self.nodes.get(id).map(|node| node.span)
    }
    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.nodes.get(id).map(|node| node.tag.as_str())
    }
    /// The latest resolved cascade value, including changes applied by [`DataStore::flush`].
    /// Edge shorthands are exposed as their resolved longhands. Paint samples and text drafts
    /// belong to the tree, while this accessor returns the authored value.
    pub fn active_prop(&self, id: NodeId, prop: &str) -> Option<UiValue> {
        let prop = normalized(self.tag(id)?, prop);
        find_prop(self.changes.borrow().values.get(&id)?, prop).cloned()
    }
    pub fn take_delta(&mut self) -> MountDelta {
        let mut delta = MountDelta::default();
        for (id, change) in self.changes.borrow_mut().pending.drain() {
            match change {
                Change::Spawned => delta.spawned.push(id),
                Change::Properties => delta.props_changed.push(id),
                Change::Removed => delta.removed.push(id),
            }
        }
        delta.spawned.sort_unstable();
        delta.props_changed.sort_unstable();
        delta.removed.sort_unstable();
        delta
    }
    /// Returns applicable motion or cue declarations in ascending cascade order.
    pub fn style_declarations(
        &self,
        id: NodeId,
        name: &str,
    ) -> impl Iterator<Item = &[BlueprintEntry]> {
        self.nodes
            .get(id)
            .into_iter()
            .flat_map(MountedNode::properties)
            .filter_map(move |Property(property, value, _)| match value {
                PropertyValue::Declaration(entries, _) if property == name => {
                    Some(entries.as_ref())
                }
                _ => None,
            })
    }
    pub fn flush(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<FlushStats> {
        let derived = store.evaluate_derived(tree);
        let config = &mut self.config;
        if config.store_revision != store.change_revision() {
            let dirty = |(&path, &rev)| store.revision(path) != Some(rev);
            if config.watched.iter().any(dirty) {
                let nodes = config.stage_transaction(tree, store, &self.program, None, false)?;
                self.reconcile(tree, store, self.root, nodes);
            } else {
                config.store_revision = store.change_revision();
            }
        }
        let changed: SmallVec<[_; 8]> = tree
            .drain_pseudo_dirty(|id| self.nodes.contains_key(*id))
            .collect();
        for id in changed {
            let node = &mut self.nodes[id];
            let state = tree.pseudo_state(id);
            if state != node.state {
                node.state = state;
                refresh_node(tree, store, id, node, &self.changes, false);
            }
        }
        let mut stats = store.flush(tree);
        stats.derived_evaluated += derived;
        Ok(stats)
    }
    /// Applies theme layers in order. Subtree theme overrides retain precedence.
    pub fn set_themes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        names: impl IntoIterator<Item = SmolStr>,
    ) -> Result<()> {
        let themes: ThemeStack = names.into_iter().collect();
        if self.config.themes == themes {
            return Ok(());
        }
        let layers = self.config.themes.iter().chain(&themes);
        let mut styles = layers.filter_map(|name| self.program.themes.get(name));
        let styles_changed = styles.any(|theme| !theme.rules.is_empty());
        if styles_changed || !self.config.watched.is_empty() {
            let nodes =
                self.config
                    .stage_transaction(tree, store, &self.program, Some(themes), false)?;
            self.reconcile(tree, store, self.root, nodes);
        } else {
            let tokens = self.program.theme_tokens(&themes)?;
            self.config.tokens = self.config.set_tokens(store, tokens);
            self.config.themes = themes;
        }
        self.flush(tree, store).map(drop)
    }
    /// Updates the top cascade tier. Clearing a property reveals its underlying value.
    pub fn set_transition_value(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: NodeId,
        property: &str,
        value: Option<UiValue>,
    ) -> bool {
        let Some(node) = self.nodes.get_mut(id) else {
            return false;
        };
        let prop = normalized(&node.tag, property);
        let position = node
            .active
            .iter()
            .position(|Property(name, _, _)| name == prop);
        match (position, value.map(PropertyValue::Literal)) {
            (Some(i), Some(value)) if node.active[i].1 != value => node.active[i].1 = value,
            (None, Some(value)) => {
                node.active
                    .push(Property(prop.into(), value, PseudoState::empty()))
            }
            (Some(i), None) => drop(node.active.remove(i)),
            _ => return false,
        }
        refresh_node(tree, store, id, node, &self.changes, false);
        true
    }
    /// Removes the mount and returns its final delta for external state cleanup.
    pub fn unmount(mut self, tree: &mut UiTree, store: &mut DataStore) -> MountDelta {
        self.remove(tree, store, self.root);
        let _ = store.replace_computed(self.config.computed.drain().map(|id| (id, None)));
        self.take_delta()
    }
    fn reconcile(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        parent: NodeId,
        desired: Vec<Desired>,
    ) {
        let mut old = SmallVec::<[NodeId; 16]>::from_slice(tree.children(parent));
        let same_key = |(id, item): &(&NodeId, &Desired)| {
            self.nodes
                .get(**id)
                .is_some_and(|node| node.identity == item.node.identity)
        };
        let prefix = old.iter().zip(&desired).take_while(same_key).count();
        let mut keys: FxHashMap<_, _> = old
            .iter()
            .enumerate()
            .skip(prefix)
            .filter_map(|(index, &id)| {
                self.nodes
                    .get(id)
                    .map(|node| (node.identity.clone(), index))
            })
            .collect();
        let mut next = SmallVec::<[NodeId; 16]>::with_capacity(desired.len());
        for (index, desired) in desired.into_iter().enumerate() {
            let mut node = desired.node;
            let previous = if index < prefix {
                Some(index)
            } else {
                keys.remove(&node.identity)
            };
            let id = if let Some(index) = previous {
                std::mem::take(&mut old[index])
            } else {
                let id = tree.spawn(kind(&node.tag), NodeStyle::default());
                self.changes
                    .borrow_mut()
                    .pending
                    .insert(id, Change::Spawned);
                tree.append_child(parent, id).expect("mounted parent");
                if node.identity.ordinal.is_none() {
                    tree.set_key(id, node.identity.key.clone())
                        .expect("mounted node");
                }
                id
            };
            node.state = tree.pseudo_state(id);
            let mut changed = true;
            if let Some(old) = self.nodes.get_mut(id) {
                node.active = std::mem::take(&mut old.active);
                node.effects = old.effects.take();
                if old.tag != node.tag {
                    self.changes.borrow_mut().changed(id);
                }
                changed = old.tag != node.tag || old.props != node.props || old.state != node.state;
            }
            if changed {
                refresh_node(
                    tree,
                    store,
                    id,
                    &mut node,
                    &self.changes,
                    previous.is_none(),
                );
            }
            self.nodes.insert(id, node);
            tree.set_event_actions(id, &desired.actions);
            tree.set_write_bindings(id, &desired.writes);
            self.reconcile(tree, store, id, desired.children);
            next.push(id);
        }
        for id in old.into_iter().filter(|id| *id != NodeId::default()) {
            self.remove(tree, store, id);
        }
        tree.reorder_children(parent, &next)
            .expect("mounted children");
    }
    fn remove(&mut self, tree: &mut UiTree, store: &mut DataStore, root: NodeId) {
        let mut nodes: SmallVec<[NodeId; 16]> = smallvec![root];
        while let Some(id) = nodes.pop() {
            nodes.extend_from_slice(tree.children(id));
            if self.nodes.remove(id).is_some() {
                self.changes.borrow_mut().remove(id);
            }
            store.unsubscribe_node(id);
        }
        tree.remove_subtree(root);
    }
}

/// Mounts a template with local values and tokens scoped to `namespace`.
pub fn mount_blueprint(
    tree: &mut UiTree,
    store: &mut DataStore,
    blueprint: UiBlueprint,
    template: &str,
    namespace: Option<MountId>,
) -> Result<MountedBlueprint> {
    mount_blueprint_with_tags(tree, store, blueprint, template, namespace, &[])
}

/// Mounts a template and validates registered third-party tags on mount and source reload.
pub fn mount_blueprint_with_tags(
    tree: &mut UiTree,
    store: &mut DataStore,
    blueprint: UiBlueprint,
    template: &str,
    namespace: Option<MountId>,
    custom_tags: &[CustomTagSpec],
) -> Result<MountedBlueprint> {
    let program = Program::compile(blueprint, custom_tags)?;
    let mut config = MountConfig {
        template: template.into(),
        namespace,
        custom_tags: custom_tags.to_vec(),
        ..MountConfig::default()
    };
    let desired = config.stage_transaction(tree, store, &program, None, true)?;
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut mounted = MountedBlueprint {
        root,
        program,
        config,
        nodes: SecondaryMap::new(),
        changes: Rc::default(),
    };
    mounted.reconcile(tree, store, root, desired);
    store.flush(tree);
    Ok(mounted)
}
/// Applies a validated source change in place, preserving surviving node identities.
pub fn patch_blueprint(
    tree: &mut UiTree,
    store: &mut DataStore,
    mounted: &mut MountedBlueprint,
    blueprint: UiBlueprint,
) -> Result<()> {
    let config = &mut mounted.config;
    let program = Program::compile(blueprint, &config.custom_tags)?;
    let desired = config.stage_transaction(tree, store, &program, None, true)?;
    mounted.reconcile(tree, store, mounted.root, desired);
    mounted.program = program;
    store.flush(tree);
    Ok(())
}
fn normalized<'a>(tag: &str, prop: &'a str) -> &'a str {
    match prop {
        "bg" => "background",
        "color" => "text-color",
        "align" => "align-items",
        "text" | "label" if matches!(tag, "text" | "button" | "text_input" | "text-input") => {
            "value"
        }
        "atlas" => "texture",
        _ => prop,
    }
}
fn kind(tag: &str) -> NodeKind {
    match tag {
        "text" | "button" | "text_input" | "text-input" => NodeKind::Text(SmolStr::default()),
        "sprite" | "nine_slice" => NodeKind::Sprite {
            texture: TextureId::default(),
            uv: UvRect::FULL,
            nine_slice: None,
        },
        "viewport" => NodeKind::Viewport {
            texture: TextureId::default(),
            interactive: false,
        },
        "custom" => NodeKind::Custom {
            material: MaterialId::default(),
        },
        _ => NodeKind::Box,
    }
}
fn edges(group: &str) -> Option<&'static [&'static str]> {
    macro_rules! edges {
        ($($group:literal),+; $($side:literal),+) => {
            edges!(@groups [$($side),+] $($group),+)
        };
        (@groups $sides:tt $($group:literal),+) => {
            match group { $($group => Some(edges!(@sides $group $sides)),)+ _ => None }
        };
        (@sides $group:literal [$($side:literal),+]) => { &[$(concat!($group, "-", $side)),+] };
    }
    edges!("padding", "margin", "inset"; "start", "end", "top", "bottom", "left", "right")
}

fn refresh_node(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    changes: &Rc<RefCell<MountChanges>>,
    spawned: bool,
) {
    let effects = Effects::collect(node.properties().filter_map(
        |Property(_, prop, _)| match prop {
            PropertyValue::Declaration(_, effect) => Some(effect),
            _ => None,
        },
    ));
    let previous_effects = node.effects.take();
    let empty = Effects::default();
    let old_effects = previous_effects.as_deref().unwrap_or(&empty);
    let animation_changed = old_effects.animation != effects.animation;
    let effects_changed = *old_effects != effects;
    effects.set_cues(tree, id, old_effects);
    if !spawned {
        effects.set_transitions(tree, id, old_effects);
    }
    let tag = node.tag.as_str();
    let mut kind = kind(tag);
    let mut style = NodeStyle {
        focusable: matches!(tag, "toggle" | "dropdown" | "drag_number")
            || tag != "text" && matches!(kind, NodeKind::Text(_)),
        ..Default::default()
    };
    if matches!(tag, "scroll_view" | "scroll-view") {
        style.overflow = Overflow::Scroll;
    }
    let mut text = TextStyle {
        direction: TextDirection::Inherit,
        ..Default::default()
    };
    let mut claimed: SmallVec<[&str; 16]> = SmallVec::new();
    let mut bindings = SmallVec::<[_; 2]>::new();
    let mut edge_props = SmallVec::<[_; 6]>::new();
    let mut values = ActiveProps::new();
    for Property(name, prop, _) in node.active.iter().rev().chain(node.properties().rev()) {
        let group = name.split('-').next().unwrap_or(name);
        if let Some(sides) = edges(group) {
            edge_props.push((name.as_str(), prop, group, sides));
            continue;
        }
        let deferred = name == "value" && tree.is_text_editing(id);
        if !claimed.contains(&name.as_str())
            && let Some((value, expr)) = prop.resolve(store, deferred)
        {
            claimed.push(name.as_str());
            kind.apply_property(name, &value);
            style.apply_property(name, &value);
            text.apply_property(name, &value);
            if let Some(expr) = expr {
                bindings.push((name.clone(), expr, Some(value.clone())));
            }
            values.push((name.clone(), value));
        }
    }
    // Bind each edge to the highest applicable length, with its lower-priority value as fallback.
    let mut chosen = FxHashMap::<&str, ResolvedProperty>::default();
    for (name, prop, group, sides) in edge_props.into_iter().rev() {
        let shorthand = name == group;
        let Some((value, expr)) = prop.resolve(store, false) else {
            continue;
        };
        let valid = value.length().is_some();
        let applicable = sides
            .iter()
            .enumerate()
            .filter(|(_, side)| shorthand || name == **side);
        for (index, &side) in applicable {
            let physical = index >= 4;
            let clear = shorthand && physical;
            let default = if physical || group == "inset" {
                UiValue::Null
            } else {
                UiValue::I64(0)
            };
            let (seed, bound) = chosen.entry(side).or_insert((default, None));
            if let Some(expr) = &expr {
                *bound = Some(CompiledExpr::length_or(expr, bound.take(), seed, clear));
            } else if valid {
                *bound = None;
            }
            if valid {
                *seed = if clear { UiValue::Null } else { value.clone() };
            }
        }
    }
    for (name, (value, expr)) in chosen {
        style.apply_property(name, &value);
        if let Some(expr) = expr {
            bindings.push((name.into(), expr, Some(value.clone())));
        }
        values.push((name.into(), value));
    }
    drop(claimed);
    values.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    if !animation_changed && let Some(current) = tree.style(id) {
        effects.preserve_animation_style(&mut style, current);
    }
    if !matches!(kind, NodeKind::Text(_)) || !tree.is_text_editing(id) {
        tree.set_kind(id, kind).expect("mounted node");
    }
    tree.set_style(id, style).expect("mounted node");
    if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
        tree.set_text_style(id, text).expect("mounted node");
    }
    let spatial = {
        let active = changes.borrow();
        let previous = active
            .values
            .get(&id)
            .map_or(&[][..], |props| props.as_slice());
        TRANSFORM_PROPERTIES
            .iter()
            .filter_map(|&(name, property)| {
                if !animation_changed && effects.animates(property) {
                    return None;
                }
                let old = find_prop(previous, name);
                let value = find_prop(&values, name);
                (old != value || (animation_changed && old_effects.animates(property)))
                    .then(|| (name, value.unwrap_or(&UiValue::Null)))
            })
            .collect::<SmallVec<[_; 5]>>()
    };
    for (name, value) in spatial {
        tree.apply_property(id, name, value);
    }
    if spawned {
        // Initialize newly mounted nodes at their authored values before enabling transitions.
        effects.set_transitions(tree, id, old_effects);
    }
    if animation_changed {
        tree.set_animation(id, effects.animation.as_deref().cloned());
    }
    let mut active = changes.borrow_mut();
    if active
        .values
        .get(&id)
        .map_or(!values.is_empty(), |old| old != &values)
    {
        if values.is_empty() {
            active.values.remove(&id);
        } else {
            active.values.insert(id, values);
        }
        active.changed(id);
    }
    if effects_changed {
        active.changed(id);
    }
    drop(active);
    store.replace_bindings(id, bindings);
    store.track_mount(id, changes, |name| effects.animates_prop(name));
    node.effects = if effects_changed {
        (effects != empty).then(|| Box::new(effects))
    } else {
        previous_effects
    };
}

fn find_prop<'a>(props: &'a [(SmolStr, UiValue)], name: &str) -> Option<&'a UiValue> {
    props
        .iter()
        .find_map(|(prop, value)| (prop == name).then_some(value))
}
