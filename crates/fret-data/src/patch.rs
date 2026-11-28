//! Mounts declarative UI and reconciles source changes against the retained tree.

use std::sync::Arc;

use fret_core::layout::{Overflow, ViewportMetrics};
use fret_core::text::{TextDirection, TextStyle};
use fret_core::{
    ActionId, CommitPolicy, NodeId, NodeKind, NodeStyle, PseudoState, UiTree, WriteBinding,
};
use fret_render::{MaterialId, TextureId, UvRect};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use crate::blueprint::{
    BlueprintEntry, BlueprintError, BlueprintNode, PropExpr, SourceSpan, TemplateDef, UiBlueprint,
};
use crate::expr::CompiledExpr;
use crate::store::{DataStore, FlushStats};
use crate::value::{MountId, PathId, PathInterner, PathOrigin, UiValue, ValueKey, ValueKind};

fn invalid(span: SourceSpan, message: impl Into<String>) -> BlueprintError {
    BlueprintError::invalid(span, message)
}

fn arg(node: &BlueprintNode, index: usize) -> &BlueprintEntry {
    node.arg(index).expect("validated declaration")
}

fn name(node: &BlueprintNode) -> &str {
    arg(node, 0).as_str().expect("validated declaration name")
}

fn literal(entry: &BlueprintEntry) -> Option<&UiValue> {
    if let PropExpr::Literal(value) = &entry.value {
        Some(value)
    } else {
        None
    }
}

fn text(entry: Option<&BlueprintEntry>) -> Option<&str> {
    entry.and_then(BlueprintEntry::as_str)
}

#[derive(Debug, Clone)]
struct Selector {
    base: SmolStr,
    states: PseudoState,
    specificity: u8,
}

impl Selector {
    fn parse(selector: &str, span: SourceSpan) -> Result<Self, BlueprintError> {
        let mut parts = selector.split(':');
        let base = parts.next().unwrap_or_default();
        let mut states = PseudoState::empty();
        for pseudo in parts {
            states |= match pseudo {
                "hover" => PseudoState::HOVERED,
                "active" => PseudoState::ACTIVE,
                "focus" => PseudoState::FOCUSED,
                "focus-visible" => PseudoState::FOCUS_VISIBLE,
                "disabled" => PseudoState::DISABLED,
                "drag-over" => PseudoState::DRAG_OVER,
                _ => return Err(invalid(span, format!("unknown pseudo-state `{pseudo}`"))),
            };
        }
        let specificity = if base.contains('#') {
            3
        } else if base.contains('.') {
            2
        } else if base.is_empty() || base == "*" {
            0
        } else {
            1
        };
        Ok(Self {
            base: base.into(),
            states,
            specificity,
        })
    }

    fn matches(&self, tag: &str, classes: &str, id: Option<&str>) -> bool {
        let mut rest = self.base.as_str();
        let end = rest.find(['.', '#']).unwrap_or(rest.len());
        if !matches!(&rest[..end], "" | "*") && &rest[..end] != tag {
            return false;
        }
        rest = &rest[end..];
        while let Some((marker, value)) = rest.split_at_checked(1) {
            let end = value.find(['.', '#']).unwrap_or(value.len());
            let key = &value[..end];
            if (marker == "#" && id != Some(key))
                || (marker == "." && !classes.split_ascii_whitespace().any(|class| class == key))
            {
                return false;
            }
            rest = &value[end..];
        }
        true
    }
}

#[derive(Debug)]
struct Rules {
    selector: Selector,
    namespace: SmolStr,
    properties: Vec<BlueprintNode>,
}

#[derive(Debug)]
struct Program {
    source: UiBlueprint,
    symbols: PathInterner,
    expressions: FxHashMap<SourceSpan, CompiledExpr>,
    styles: Vec<Rules>,
    themes: FxHashMap<SmolStr, Vec<Rules>>,
    local: FxHashSet<SmolStr>,
    externs: FxHashMap<SmolStr, (ValueKind, bool, SourceSpan)>,
    actions: FxHashSet<SmolStr>,
}

impl Program {
    fn compile(source: UiBlueprint) -> Result<Self, BlueprintError> {
        let mut symbols = PathInterner::new();
        let mut expressions = FxHashMap::default();
        for node in source
            .templates
            .iter()
            .flat_map(|template| &template.roots)
            .chain(source.styles.iter().flat_map(|style| &style.properties))
            .chain(&source.states)
            .chain(&source.computed)
            .chain(&source.themes)
        {
            compile_entries(&source, node, &mut symbols, &mut expressions)?;
        }
        let styles = source
            .styles
            .iter()
            .map(|rule| {
                Ok(Rules {
                    selector: Selector::parse(&rule.selector, rule.span)?,
                    namespace: source.namespace(rule.span.file_id).into(),
                    properties: rule.properties.clone(),
                })
            })
            .collect::<Result<_, BlueprintError>>()?;
        let mut themes = FxHashMap::default();
        for theme in &source.themes {
            let namespace = source.namespace(theme.span.file_id);
            let key = SmolStr::new(source.canonical_name(theme.span.file_id, name(theme)));
            let rules = themes.entry(key).or_insert_with(Vec::new);
            for style in theme.children.iter().filter(|node| node.tag == "style") {
                rules.push(Rules {
                    selector: Selector::parse(name(style), style.span)?,
                    namespace: namespace.into(),
                    properties: style.children.clone(),
                });
            }
        }
        let local = source
            .states
            .iter()
            .chain(&source.computed)
            .map(|node| SmolStr::new(source.canonical_name(node.span.file_id, name(node))))
            .collect();
        let mut externs = FxHashMap::default();
        for node in &source.externs {
            let kind = match arg(node, 1).as_str().unwrap_or_default() {
                "null" => ValueKind::Null,
                "bool" => ValueKind::Bool,
                "i32" | "i64" | "int" => ValueKind::I64,
                "f32" | "f64" | "float" => ValueKind::F64,
                "vec2" => ValueKind::Vec2,
                "vec3" => ValueKind::Vec3,
                "vec4" => ValueKind::Vec4,
                "color" => ValueKind::Color,
                "length" => ValueKind::Length,
                "string" | "str" => ValueKind::Str,
                "texture" => ValueKind::Texture,
                "list" => ValueKind::List,
                "object" => ValueKind::Object,
                _ => return Err(invalid(arg(node, 1).span, "unknown extern value kind")),
            };
            let read_only = node.prop("read-only").and_then(literal) == Some(&UiValue::Bool(true));
            externs.insert(name(node).into(), (kind, read_only, node.span));
        }
        let actions = source
            .actions
            .iter()
            .map(|node| SmolStr::new(name(node)))
            .collect();
        let program = Self {
            source,
            symbols,
            expressions,
            styles,
            themes,
            local,
            externs,
            actions,
        };
        let mut done = FxHashSet::default();
        for template in &program.source.templates {
            program.check_template(template, &mut FxHashSet::default(), &mut done)?;
        }
        Ok(program)
    }

    fn template(&self, name: &str, span: SourceSpan) -> Result<&TemplateDef, BlueprintError> {
        self.source
            .templates
            .iter()
            .find(|template| template.name == name)
            .ok_or_else(|| invalid(span, format!("unknown template `{name}`")))
    }

    fn check_template<'a>(
        &'a self,
        template: &'a TemplateDef,
        visiting: &mut FxHashSet<&'a str>,
        done: &mut FxHashSet<&'a str>,
    ) -> Result<(), BlueprintError> {
        if done.contains(template.name.as_str()) {
            return Ok(());
        }
        if !visiting.insert(template.name.as_str()) {
            return Err(invalid(
                template.span,
                format!("template cycle through `{}`", template.name),
            ));
        }
        let mut walk: Vec<_> = template.roots.iter().collect();
        while let Some(node) = walk.pop() {
            if node.tag == "use" {
                let entry = arg(node, 0);
                let template = self.source.canonical_name(node.span.file_id, name(node));
                self.check_template(self.template(&template, entry.span)?, visiting, done)?;
            }
            for entry in node.entries.iter() {
                let property = entry.name.as_deref().unwrap_or_default();
                if property.starts_with("bind:") {
                    let Some(CompiledExpr::Direct(path)) = self.expressions.get(&entry.span) else {
                        return Err(invalid(
                            entry.span,
                            "two-way binding requires a single path",
                        ));
                    };
                    let path = self.symbols.resolve(*path).expect("interned path");
                    let canonical = self.source.canonical_name(entry.span.file_id, path);
                    let derived = self.source.computed.iter().any(|node| {
                        self.source.canonical_name(node.span.file_id, name(node)) == canonical
                    });
                    if derived
                        || token_path(path)
                        || self
                            .externs
                            .get(path)
                            .is_some_and(|&(_, read_only, _)| read_only)
                    {
                        return Err(invalid(entry.span, format!("path `{path}` is read-only")));
                    }
                }
                if property.starts_with("on-")
                    && !self.actions.is_empty()
                    && entry
                        .as_str()
                        .is_none_or(|action| !self.actions.contains(action))
                {
                    return Err(invalid(entry.span, "action is not declared"));
                }
            }
            walk.extend(&node.children);
        }
        visiting.remove(template.name.as_str());
        done.insert(template.name.as_str());
        Ok(())
    }

    fn install(
        &self,
        store: &mut DataStore,
        namespace: Option<&MountId>,
        previous: &[PathId],
    ) -> Result<Vec<PathId>, BlueprintError> {
        for (name, &(kind, _, span)) in &self.externs {
            let value = store.find_path(name).and_then(|path| store.get(path));
            if value.is_some_and(|value| {
                !matches!(value, UiValue::Null) && ValueKind::from(value) != kind
            }) {
                return Err(invalid(
                    span,
                    format!("host path `{name}` must contain {kind:?}"),
                ));
            }
        }
        let mut current = Vec::new();
        let mut definitions = Vec::new();
        for node in &self.source.computed {
            let path = self.source.canonical_name(node.span.file_id, name(node));
            let id = intern(store, namespace, &path, PathOrigin::Local);
            let mut expr = self.expressions[&arg(node, 1).span].clone();
            expr.remap_paths(|id| {
                let path = self.symbols.resolve(id).expect("interned path");
                self.path(store, namespace, node.span.file_id, path)
            });
            current.push(id);
            definitions.push((id, Some(expr)));
        }
        definitions.extend(
            previous
                .iter()
                .filter(|id| !current.contains(id))
                .map(|&id| (id, None)),
        );
        store.replace_computed(&definitions).map_err(|error| {
            let span = self
                .source
                .computed
                .first()
                .map_or(SourceSpan::default(), |node| arg(node, 1).span);
            invalid(span, error.to_string())
        })?;
        for node in &self.source.states {
            let path = self.source.canonical_name(node.span.file_id, name(node));
            let id = intern(store, namespace, &path, PathOrigin::Local);
            let entry = arg(node, 1);
            let value = if let Some(value) = literal(entry) {
                value.clone()
            } else {
                let mut expr = self.expressions[&entry.span].clone();
                expr.remap_paths(|id| {
                    self.path(
                        store,
                        namespace,
                        node.span.file_id,
                        self.symbols.resolve(id).expect("interned path"),
                    )
                });
                store.evaluate(&expr)
            };
            store.set_path_kind(id, PathOrigin::Local);
            store.set_default(id, value);
        }
        for &id in &current {
            store.set_path_kind(id, PathOrigin::Local);
        }
        Ok(current)
    }

    fn path(
        &self,
        store: &mut DataStore,
        namespace: Option<&MountId>,
        file: u32,
        path: &str,
    ) -> PathId {
        if path.starts_with("$env.") || path == "$locale.rev" || path == "ui.input.device" {
            store.path_with_origin(path, PathOrigin::Token)
        } else if token_path(path) {
            intern(store, namespace, path, PathOrigin::Token)
        } else {
            let name = self.source.canonical_name(file, path);
            if self.local.contains(name.as_ref()) {
                intern(store, namespace, &name, PathOrigin::Local)
            } else {
                store.path(path)
            }
        }
    }
}

fn token_path(path: &str) -> bool {
    path.starts_with('$') || path == "ui.input.device"
}

fn intern(
    store: &mut DataStore,
    namespace: Option<&MountId>,
    path: &str,
    origin: PathOrigin,
) -> PathId {
    match namespace {
        Some(mount) => store.path_with_origin(&mount.qualify(path), origin),
        None => store.path_with_origin(path, origin),
    }
}

fn compile_entries(
    source: &UiBlueprint,
    node: &BlueprintNode,
    symbols: &mut PathInterner,
    out: &mut FxHashMap<SourceSpan, CompiledExpr>,
) -> Result<(), BlueprintError> {
    for entry in node.entries.iter() {
        let mut expr = match &entry.value {
            PropExpr::Literal(_) | PropExpr::Asset(_) => continue,
            PropExpr::Token(token) => CompiledExpr::Direct(
                symbols.intern(&source.canonical_token(entry.span.file_id, token)),
            ),
            PropExpr::Localize(key) => CompiledExpr::Localize {
                key: key.clone(),
                attr: None,
                args: SmallVec::new(),
                fallback: None,
            },
            PropExpr::Binding(code) => CompiledExpr::compile(code, |path| {
                let path = if token_path(path) {
                    source.canonical_token(entry.span.file_id, path)
                } else {
                    std::borrow::Cow::Borrowed(path)
                };
                symbols.intern(&path)
            })
            .map_err(|error| invalid(entry.span, error.to_string()))?,
        };
        if let CompiledExpr::Localize { fallback, .. } = &mut expr {
            *fallback = text(node.prop("fallback")).map(SmolStr::new);
        }
        out.insert(entry.span, expr);
    }
    for child in &node.children {
        compile_entries(source, child, symbols, out)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
enum Input {
    Literal(UiValue),
    Bound(Arc<CompiledExpr>),
    Declaration(Arc<[BlueprintEntry]>),
}

fn is_declaration(name: &str) -> bool {
    matches!(name, "transition" | "animation") || name.starts_with("cue-")
}

#[derive(Debug, Clone, PartialEq)]
struct Property {
    name: SmolStr,
    value: Input,
    state: PseudoState,
    priority: (u8, u8),
}

type ThemeStack = SmallVec<[SmolStr; 4]>;
type TokenValues = FxHashMap<SmolStr, UiValue>;

fn scoped_token(theme: &str, token: &str) -> SmolStr {
    format_smolstr!("$theme::{theme}::{token}")
}

fn token_entries<'a>(
    source: &UiBlueprint,
    blocks: impl IntoIterator<Item = &'a BlueprintNode>,
    out: &mut FxHashMap<SmolStr, &'a BlueprintEntry>,
) {
    for node in blocks {
        match node.tag.as_str() {
            "tokens" => token_entries(source, &node.children, out),
            "style" => {}
            name => {
                if let Some(entry) = node.arg(0) {
                    let name = name.strip_prefix('$').unwrap_or(name);
                    let path = format_smolstr!("${name}");
                    out.insert(
                        SmolStr::new(source.canonical_token(node.span.file_id, &path)),
                        entry,
                    );
                }
            }
        }
    }
}

fn theme_tokens(program: &Program, themes: &ThemeStack) -> Result<TokenValues, BlueprintError> {
    let mut active = FxHashMap::default();
    token_entries(&program.source, &program.source.tokens, &mut active);
    let mut overlays = FxHashMap::<SmolStr, Vec<&BlueprintNode>>::default();
    for node in &program.source.themes {
        overlays
            .entry(SmolStr::new(
                program.source.canonical_name(node.span.file_id, name(node)),
            ))
            .or_default()
            .extend(&node.children);
    }
    for theme in themes {
        let nodes = overlays
            .get(theme)
            .ok_or_else(|| invalid(SourceSpan::default(), format!("unknown theme `{theme}`")))?;
        token_entries(&program.source, nodes.iter().copied(), &mut active);
    }
    let resolve = |entries: &FxHashMap<SmolStr, &BlueprintEntry>,
                   values: &mut TokenValues,
                   theme: Option<&str>| {
        for (path, &entry) in entries {
            let mut value = entry;
            let mut depth = 0;
            while let PropExpr::Token(token) = &value.value {
                depth += 1;
                if depth > entries.len() {
                    return Err(invalid(value.span, "theme token dependency cycle"));
                }
                let token = program.source.canonical_token(value.span.file_id, token);
                value = entries
                    .get(token.as_ref())
                    .ok_or_else(|| invalid(value.span, format!("unknown theme token `{token}`")))?;
            }
            let value = literal(value)
                .ok_or_else(|| invalid(value.span, "expected a token literal or reference"))?;
            values.insert(
                theme.map_or_else(|| path.clone(), |theme| scoped_token(theme, path)),
                value.clone(),
            );
        }
        Ok(())
    };
    let mut values = FxHashMap::default();
    resolve(&active, &mut values, None)?;
    for (theme, nodes) in overlays {
        let mut scoped = active.clone();
        token_entries(&program.source, nodes, &mut scoped);
        resolve(&scoped, &mut values, Some(&theme))?;
    }
    Ok(values)
}

fn install_tokens(
    store: &mut DataStore,
    namespace: Option<&MountId>,
    current: TokenValues,
    previous: &mut FxHashSet<PathId>,
) {
    let mut retained = FxHashSet::default();
    for (path, value) in current {
        let id = intern(store, namespace, &path, PathOrigin::Token);
        store.set_path_kind(id, PathOrigin::Token);
        store.set(id, value);
        retained.insert(id);
    }
    for id in previous.difference(&retained) {
        store.set(*id, UiValue::Null);
    }
    *previous = retained;
}

/// Publishes the host's responsive environment to declarative expressions.
pub fn set_environment(
    store: &mut DataStore,
    view: ViewportMetrics,
    breakpoint: &str,
    reduced_motion: bool,
) {
    for (name, value) in [
        ("$env.vw", view.size.0),
        ("$env.vh", view.size.1),
        ("$env.safe-top", view.safe_area.top),
        ("$env.safe-right", view.safe_area.right),
        ("$env.safe-bottom", view.safe_area.bottom),
        ("$env.safe-left", view.safe_area.left),
    ] {
        let path = store.path_with_origin(name, PathOrigin::Token);
        store.set(path, UiValue::F64(f64::from(value)));
    }
    for (name, value) in [
        ("$env.bp", UiValue::Str(breakpoint.into())),
        ("$env.reduced-motion", UiValue::Bool(reduced_motion)),
    ] {
        let path = store.path_with_origin(name, PathOrigin::Token);
        store.set(path, value);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Identity {
    group: SmolStr,
    key: SmolStr,
    ordinal: Option<usize>,
}

#[derive(Debug)]
struct Desired {
    identity: Identity,
    tag: SmolStr,
    key: Option<SmolStr>,
    span: SourceSpan,
    props: Vec<Property>,
    actions: SmallVec<[(SmolStr, ActionId); 2]>,
    writes: SmallVec<[(SmolStr, WriteBinding); 1]>,
    children: Vec<Desired>,
}

#[derive(Debug, Default)]
struct Scope<'a> {
    outer: Option<&'a Scope<'a>>,
    group: SmolStr,
    theme: Option<SmolStr>,
    vars: &'a [(&'a str, UiValue)],
    row_key: Option<&'a str>,
    slots: Option<(&'a Scope<'a>, &'a [BlueprintNode])>,
}

impl Scope<'_> {
    fn lookup(&self, path: &str) -> Option<(&str, UiValue, bool)> {
        let (head, tail) = path.split_once('.').unwrap_or((path, ""));
        if let Some((_, value)) = self.vars.iter().find(|(name, _)| *name == head) {
            let field = path.split('.').skip(1).try_fold(value, |value, field| {
                if let UiValue::Object(object) = value {
                    object.get(field)
                } else {
                    None
                }
            });
            let fixed = self.row_key.is_some_and(|key| {
                key == tail
                    || key == "self" && tail.is_empty() && !matches!(value, UiValue::Object(_))
            });
            Some((&self.group, field.cloned().unwrap_or_default(), fixed))
        } else {
            self.outer.and_then(|outer| outer.lookup(path))
        }
    }
}

struct Expansion<'a> {
    program: &'a Program,
    store: &'a mut DataStore,
    namespace: Option<&'a MountId>,
    themes: &'a ThemeStack,
    watched: FxHashMap<PathId, u64>,
}

impl Expansion<'_> {
    fn input(&mut self, scope: &Scope<'_>, entry: &BlueprintEntry) -> Input {
        if let Some(value) = literal(entry) {
            return Input::Literal(value.clone());
        }
        if let PropExpr::Asset(uri) = &entry.value {
            return Input::Literal(UiValue::Str(uri.as_str().into()));
        }
        let mut expr = self.program.expressions[&entry.span].clone();
        let fixed_key = |id| {
            let path = self.program.symbols.resolve(id).expect("interned path");
            let (_, value, fixed) = scope.lookup(path)?;
            fixed.then_some(value)
        };
        if let CompiledExpr::Direct(id) = expr
            && let Some(value) = fixed_key(id)
        {
            return Input::Literal(value);
        }
        expr.fold_selector_key(fixed_key);
        expr.remap_paths(|id| {
            let path = self.program.symbols.resolve(id).expect("interned path");
            if let Some((group, value, _)) = scope.lookup(path) {
                let path = intern(
                    self.store,
                    self.namespace,
                    &format_smolstr!("@{group}.{path}"),
                    PathOrigin::Local,
                );
                self.store.set(path, value);
                return path;
            }
            if let Some(theme) = &scope.theme
                && token_path(path)
                && !path.starts_with("$env.")
                && !path.starts_with("$locale.")
                && path != "ui.input.device"
            {
                let scoped = scoped_token(theme, path);
                return intern(self.store, self.namespace, &scoped, PathOrigin::Token);
            }
            self.program
                .path(self.store, self.namespace, entry.span.file_id, path)
        });
        Input::Bound(Arc::new(expr))
    }

    fn evaluate(&mut self, scope: &Scope<'_>, entry: &BlueprintEntry) -> UiValue {
        match self.input(scope, entry) {
            Input::Literal(value) => value,
            Input::Bound(expr) => {
                for dependency in expr.dependencies() {
                    self.watched
                        .insert(dependency, self.store.revision(dependency).unwrap_or(0));
                }
                self.store.evaluate(&expr)
            }
            Input::Declaration(_) => unreachable!("only styles contain declarations"),
        }
    }

    fn visit(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[BlueprintNode],
        out: &mut Vec<Desired>,
    ) -> Result<(), BlueprintError> {
        let mut ordinals = FxHashMap::<&str, usize>::default();
        for node in nodes {
            let ordinal = ordinals.entry(node.tag.as_str()).or_default();
            let key = text(node.prop("id")).or_else(|| text(node.prop("key")));
            let identity = Identity {
                group: scope.group.clone(),
                key: key.unwrap_or(&node.tag).into(),
                ordinal: key.is_none().then_some(*ordinal),
            };
            *ordinal += 1;
            let child_group =
                || format_smolstr!("{}/{:?}:{:?}", scope.group, identity.key, identity.ordinal);
            match node.tag.as_str() {
                "if" => {
                    let condition = self.evaluate(scope, arg(node, 0));
                    if matches!(condition, UiValue::Bool(true)) {
                        self.visit(
                            &Scope {
                                outer: Some(scope),
                                group: child_group(),
                                theme: scope.theme.clone(),
                                slots: scope.slots,
                                ..Scope::default()
                            },
                            &node.children,
                            out,
                        )?;
                    } else if !matches!(condition, UiValue::Bool(false) | UiValue::Null) {
                        return Err(invalid(
                            arg(node, 0).span,
                            "condition must resolve to a boolean",
                        ));
                    }
                }
                "for" => {
                    let input = node.prop("in").expect("validated for");
                    let rows = self.evaluate(scope, input);
                    let UiValue::List(rows) = rows else {
                        if rows == UiValue::Null {
                            continue;
                        }
                        return Err(invalid(input.span, "`for` requires a list value"));
                    };
                    let var = text(node.prop("item")).expect("validated for");
                    let key = text(node.prop("key")).expect("validated for");
                    let group = child_group();
                    let mut seen = FxHashSet::default();
                    for row in rows.iter() {
                        let value = if let UiValue::Object(fields) = row {
                            fields.get(key)
                        } else if key == "self" {
                            Some(row)
                        } else {
                            None
                        };
                        let value = value
                            .and_then(|value| ValueKey::try_from(value).ok())
                            .filter(|value| *value != ValueKey::Null)
                            .ok_or_else(|| {
                                invalid(input.span, format!("row requires a stable `{key}` key"))
                            })?;
                        let group = format_smolstr!("{group}/{value:?}");
                        if !seen.insert(value) {
                            return Err(invalid(input.span, "duplicate row key"));
                        }
                        self.visit(
                            &Scope {
                                outer: Some(scope),
                                group,
                                theme: scope.theme.clone(),
                                vars: &[(var, row.clone())],
                                row_key: Some(key),
                                slots: scope.slots,
                            },
                            &node.children,
                            out,
                        )?;
                    }
                }
                "use" => {
                    let template = self
                        .program
                        .source
                        .canonical_name(node.span.file_id, name(node));
                    let template = self.program.template(&template, node.span)?;
                    let mut vars = SmallVec::<[_; 2]>::new();
                    for entry in node.entries.iter() {
                        if let Some(name) = entry.name.as_deref()
                            && !matches!(name, "id" | "key")
                        {
                            vars.push((name, self.evaluate(scope, entry)));
                        }
                    }
                    self.visit(
                        &Scope {
                            outer: Some(scope),
                            group: child_group(),
                            theme: scope.theme.clone(),
                            vars: &vars,
                            slots: Some((scope, &node.children)),
                            ..Scope::default()
                        },
                        &template.roots,
                        out,
                    )?;
                }
                "slot" => {
                    let slot = name(node);
                    let projected = scope.slots.and_then(|(caller, nodes)| {
                        let explicit = nodes
                            .iter()
                            .find(|child| child.tag == "slot" && text(child.arg(0)) == Some(slot));
                        let default = slot == "default"
                            && !nodes.is_empty()
                            && nodes.iter().all(|child| child.tag != "slot");
                        explicit
                            .map(|child| child.children.as_slice())
                            .or(default.then_some(nodes))
                            .map(|nodes| (caller, nodes))
                    });
                    let (outer, nodes) = projected.unwrap_or((scope, &node.children));
                    self.visit(
                        &Scope {
                            outer: Some(outer),
                            group: child_group(),
                            theme: scope.theme.clone(),
                            slots: outer.slots,
                            ..Scope::default()
                        },
                        nodes,
                        out,
                    )?;
                }
                _ => {
                    let theme = text(node.prop("theme"))
                        .map(|theme| {
                            SmolStr::new(
                                self.program.source.canonical_name(node.span.file_id, theme),
                            )
                        })
                        .or_else(|| scope.theme.clone());
                    let children_scope = Scope {
                        outer: Some(scope),
                        group: if node.children.is_empty() {
                            SmolStr::default()
                        } else {
                            child_group()
                        },
                        theme,
                        slots: scope.slots,
                        ..Scope::default()
                    };
                    let mut desired = self.element(&children_scope, node, identity, key)?;
                    self.visit(&children_scope, &node.children, &mut desired.children)?;
                    out.push(desired);
                }
            }
        }
        Ok(())
    }

    fn element(
        &mut self,
        scope: &Scope<'_>,
        node: &BlueprintNode,
        identity: Identity,
        key: Option<&str>,
    ) -> Result<Desired, BlueprintError> {
        let mut props = Vec::new();
        let mut actions = SmallVec::new();
        let mut writes = SmallVec::new();
        let file_namespace = self.program.source.namespace(node.span.file_id);
        let classes = text(node.prop("class")).unwrap_or_default();
        let rules = self.program.styles.iter().chain(
            self.themes
                .iter()
                .chain(scope.theme.iter())
                .filter_map(|name| self.program.themes.get(name))
                .flatten(),
        );
        for rule in rules {
            if rule.namespace != file_namespace || !rule.selector.matches(&node.tag, classes, key) {
                continue;
            }
            let tier = u8::from(!rule.selector.states.is_empty());
            for property in &rule.properties {
                let value = if is_declaration(&property.tag) {
                    Input::Declaration(property.entries.clone())
                } else if let Some(entry) = property.arg(0) {
                    self.property_input(scope, &property.tag, entry)
                } else {
                    continue;
                };
                props.push(Property {
                    name: normalized(&node.tag, &property.tag).into(),
                    value,
                    state: rule.selector.states,
                    priority: (tier, rule.selector.specificity),
                });
            }
        }
        let policy = match text(node.prop("commit")) {
            Some("blur") => CommitPolicy::Blur,
            Some("enter") => CommitPolicy::Enter,
            _ => CommitPolicy::Change,
        };
        for entry in node.entries.iter() {
            let property = entry.name.as_deref().unwrap_or("value");
            if matches!(
                property,
                "class" | "id" | "key" | "commit" | "theme" | "fallback"
            ) {
                continue;
            }
            if let Some(event) = property.strip_prefix("on-") {
                let action = entry
                    .as_str()
                    .ok_or_else(|| invalid(entry.span, "expected an action name"))?;
                actions.push((
                    event.into(),
                    self.store.action_interner_mut().intern(action),
                ));
                continue;
            }
            let prop = normalized(
                &node.tag,
                property.strip_prefix("bind:").unwrap_or(property),
            );
            let value = self.property_input(scope, prop, entry);
            if property.starts_with("bind:") {
                let Input::Bound(expr) = &value else {
                    return Err(invalid(entry.span, "expected a direct path"));
                };
                let CompiledExpr::Direct(path) = **expr else {
                    return Err(invalid(entry.span, "expected a direct path"));
                };
                if self.store.origin(path) == Some(PathOrigin::Token) {
                    return Err(invalid(entry.span, "token bindings are read-only"));
                }
                writes.push((
                    prop.into(),
                    WriteBinding {
                        path,
                        commit: policy,
                    },
                ));
            }
            props.push(Property {
                name: prop.into(),
                value,
                state: PseudoState::empty(),
                priority: (2, 0),
            });
        }
        Ok(Desired {
            identity,
            tag: node.tag.clone(),
            key: key.map(SmolStr::new),
            span: node.span,
            props,
            actions,
            writes,
            children: Vec::new(),
        })
    }

    fn property_input(&mut self, scope: &Scope<'_>, prop: &str, entry: &BlueprintEntry) -> Input {
        if is_declaration(prop) {
            return Input::Declaration(Arc::from([entry.clone()]));
        }
        if matches!(prop, "texture" | "atlas" | "material")
            && let PropExpr::Asset(uri) = &entry.value
        {
            let uri = self.program.source.asset_uri(entry.span.file_id, uri);
            return Input::Bound(Arc::new(CompiledExpr::Direct(
                self.store.path(uri.as_str()),
            )));
        }
        self.input(scope, entry)
    }
}

#[derive(Debug)]
struct MountedNode {
    identity: Identity,
    tag: SmolStr,
    span: SourceSpan,
    props: Vec<Property>,
    state: PseudoState,
    active: Vec<(SmolStr, UiValue)>,
}

/// The compiled source and retained node identities for one mounted template.
#[derive(Debug)]
pub struct MountedBlueprint {
    root: NodeId,
    template: SmolStr,
    namespace: Option<MountId>,
    program: Program,
    themes: ThemeStack,
    tokens: FxHashSet<PathId>,
    computed: Vec<PathId>,
    watched: FxHashMap<PathId, u64>,
    nodes: FxHashMap<NodeId, MountedNode>,
}

impl MountedBlueprint {
    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn source_span(&self, id: NodeId) -> Option<SourceSpan> {
        self.nodes.get(&id).map(|node| node.span)
    }

    pub fn blueprint(&self) -> &UiBlueprint {
        &self.program.source
    }

    /// Returns the applicable motion or cue declarations in ascending cascade order.
    pub fn style_declarations(
        &self,
        id: NodeId,
        name: &str,
    ) -> impl Iterator<Item = &[BlueprintEntry]> {
        let mut rules: SmallVec<[_; 4]> = self
            .nodes
            .get(&id)
            .into_iter()
            .flat_map(|node| {
                node.props.iter().filter_map(|prop| match &prop.value {
                    Input::Declaration(entries)
                        if prop.name == name && node.state.contains(prop.state) =>
                    {
                        Some((prop.priority, entries.as_ref()))
                    }
                    _ => None,
                })
            })
            .collect();
        rules.sort_by_key(|(priority, _)| *priority);
        rules.into_iter().map(|(_, entries)| entries)
    }

    /// Settles reactive flow, applies pseudo-state styles, and flushes property bindings.
    pub fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<FlushStats, BlueprintError> {
        let evaluated = store.evaluate_derived(tree);
        if self
            .watched
            .iter()
            .any(|(&path, &revision)| store.revision(path) != Some(revision))
        {
            let mut draft = store.draft();
            let (nodes, watched) = expand(
                &self.program,
                &mut draft,
                self.namespace.as_ref(),
                &self.themes,
                &self.template,
            )?;
            store.publish(draft);
            self.reconcile(tree, store, self.root, nodes);
            self.watched = watched;
        }
        let changed: SmallVec<[_; 8]> = tree
            .dirty_nodes()
            .iter()
            .filter_map(|&id| {
                let state = tree.pseudo_state(id);
                self.nodes
                    .get(&id)
                    .filter(|node| node.state != state)
                    .map(|_| (id, state))
            })
            .collect();
        for (id, state) in changed {
            let node = self.nodes.get_mut(&id).expect("mounted node");
            node.state = state;
            refresh_node(tree, store, id, node);
        }
        let mut stats = store.flush(tree);
        stats.derived_evaluated += evaluated;
        Ok(stats)
    }

    /// Applies theme layers in order. Subtree theme overrides still take precedence.
    pub fn set_themes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        names: impl IntoIterator<Item = SmolStr>,
    ) -> Result<(), BlueprintError> {
        let themes: ThemeStack = names.into_iter().collect();
        if self.themes == themes {
            return Ok(());
        }
        let tokens = theme_tokens(&self.program, &themes)?;
        let style_layers_changed = self.themes.iter().chain(&themes).any(|name| {
            self.program
                .themes
                .get(name)
                .is_some_and(|rules| !rules.is_empty())
        });
        if style_layers_changed || !self.watched.is_empty() {
            let mut draft = store.draft();
            let mut retained = self.tokens.clone();
            install_tokens(&mut draft, self.namespace.as_ref(), tokens, &mut retained);
            let language = draft.sync_localizer();
            draft.settle();
            let (nodes, watched) = expand(
                &self.program,
                &mut draft,
                self.namespace.as_ref(),
                &themes,
                &self.template,
            )?;
            store.publish(draft);
            if let Some((direction, locale)) = language {
                tree.set_root_language(direction, locale);
            }
            self.reconcile(tree, store, self.root, nodes);
            self.watched = watched;
            self.tokens = retained;
        } else {
            install_tokens(store, self.namespace.as_ref(), tokens, &mut self.tokens);
        }
        self.themes = themes;
        self.flush(tree, store)?;
        Ok(())
    }

    /// Updates the top cascade tier. Clearing a value reveals the current underlying value.
    pub fn set_transition_value(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: NodeId,
        property: &str,
        value: Option<UiValue>,
    ) -> bool {
        let Some(node) = self.nodes.get_mut(&id) else {
            return false;
        };
        let property = normalized(&node.tag, property);
        let position = node.active.iter().position(|(name, _)| name == property);
        match (position, value) {
            (Some(position), Some(value)) if node.active[position].1 != value => {
                node.active[position].1 = value
            }
            (None, Some(value)) => node.active.push((property.into(), value)),
            (Some(position), None) => {
                node.active.remove(position);
            }
            _ => return false,
        }
        refresh_node(tree, store, id, node);
        true
    }

    pub fn unmount(mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.remove(tree, store, self.root);
        let removed: Vec<_> = self.computed.into_iter().map(|id| (id, None)).collect();
        let _ = store.replace_computed(&removed);
    }

    fn reconcile(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        parent: NodeId,
        desired: Vec<Desired>,
    ) {
        let mut old: SmallVec<[NodeId; 16]> = tree.children(parent).iter().copied().collect();
        let mut next = SmallVec::<[NodeId; 16]>::new();
        let prefix = old
            .iter()
            .zip(&desired)
            .take_while(|(id, node)| {
                self.nodes
                    .get(id)
                    .is_some_and(|previous| previous.identity == node.identity)
            })
            .count();
        let mut by_key = FxHashMap::default();
        for (index, id) in old.iter().enumerate().skip(prefix) {
            if let Some(node) = self.nodes.get(id) {
                by_key.insert(node.identity.clone(), index);
            }
        }
        for (index, desired) in desired.into_iter().enumerate() {
            let previous = if index < prefix {
                Some(index)
            } else {
                by_key.remove(&desired.identity)
            };
            let id = match previous {
                Some(index) => std::mem::take(&mut old[index]),
                None => {
                    let id = tree.spawn(default_kind(&desired.tag), NodeStyle::default());
                    tree.append_child(parent, id).expect("mounted parent");
                    id
                }
            };
            if let Some(key) = &desired.key
                && tree.key(id) != Some(key)
            {
                tree.set_key(id, key.clone()).expect("mounted node");
            }
            let state = tree.pseudo_state(id);
            let retained = self.nodes.entry(id).or_insert_with(|| MountedNode {
                identity: desired.identity,
                tag: SmolStr::default(),
                span: desired.span,
                props: Vec::new(),
                state,
                active: Vec::new(),
            });
            if retained.tag != desired.tag
                || retained.props != desired.props
                || retained.state != state
            {
                retained.tag = desired.tag;
                retained.props = desired.props;
                retained.state = state;
                refresh_node(tree, store, id, retained);
            }
            retained.span = desired.span;
            tree.set_event_actions(id, &desired.actions);
            tree.set_write_bindings(id, &desired.writes);
            self.reconcile(tree, store, id, desired.children);
            next.push(id);
        }
        for id in old.into_iter().filter(|id| *id != NodeId::default()) {
            self.remove(tree, store, id);
        }
        tree.reorder_children(parent, &next)
            .expect("reconciled children");
    }

    fn remove(&mut self, tree: &mut UiTree, store: &mut DataStore, id: NodeId) {
        let mut nodes: SmallVec<[NodeId; 16]> = smallvec::smallvec![id];
        while let Some(id) = nodes.pop() {
            nodes.extend_from_slice(tree.children(id));
            self.nodes.remove(&id);
            store.unsubscribe_node(id);
        }
        tree.remove_subtree(id);
    }
}

fn expand(
    program: &Program,
    store: &mut DataStore,
    namespace: Option<&MountId>,
    themes: &ThemeStack,
    template: &str,
) -> Result<(Vec<Desired>, FxHashMap<PathId, u64>), BlueprintError> {
    let template = program.template(template, SourceSpan::default())?;
    let mut expansion = Expansion {
        program,
        store,
        namespace,
        themes,
        watched: FxHashMap::default(),
    };
    let mut nodes = Vec::new();
    expansion.visit(&Scope::default(), &template.roots, &mut nodes)?;
    check_identities(&nodes)?;
    Ok((nodes, expansion.watched))
}

fn check_identities(nodes: &[Desired]) -> Result<(), BlueprintError> {
    let mut seen = FxHashSet::default();
    for node in nodes {
        if node.identity.ordinal.is_none() && !seen.insert(&node.identity) {
            return Err(invalid(node.span, "duplicate sibling key"));
        }
        check_identities(&node.children)?;
    }
    Ok(())
}

pub fn mount_blueprint(
    tree: &mut UiTree,
    store: &mut DataStore,
    blueprint: UiBlueprint,
    template: &str,
) -> Result<MountedBlueprint, BlueprintError> {
    mount_in(tree, store, blueprint, template, None)
}

/// Mounts a template with its local state and tokens scoped to `namespace`.
pub fn mount_in(
    tree: &mut UiTree,
    store: &mut DataStore,
    blueprint: UiBlueprint,
    template: &str,
    namespace: Option<MountId>,
) -> Result<MountedBlueprint, BlueprintError> {
    let program = Program::compile(blueprint)?;
    let themes = ThemeStack::new();
    let tokens = theme_tokens(&program, &themes)?;
    let mut draft = store.draft();
    let mut retained_tokens = FxHashSet::default();
    install_tokens(&mut draft, namespace.as_ref(), tokens, &mut retained_tokens);
    let language = draft.sync_localizer();
    let computed = program.install(&mut draft, namespace.as_ref(), &[])?;
    draft.settle();
    let (desired, watched) = expand(&program, &mut draft, namespace.as_ref(), &themes, template)?;
    store.publish(draft);
    if let Some((direction, locale)) = language {
        tree.set_root_language(direction, locale);
    }
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut mounted = MountedBlueprint {
        root,
        template: template.into(),
        namespace,
        program,
        themes,
        tokens: retained_tokens,
        computed,
        watched,
        nodes: FxHashMap::default(),
    };
    mounted.reconcile(tree, store, root, desired);
    store.flush(tree);
    Ok(mounted)
}

/// Compiles the edited source before applying any retained-tree changes.
pub fn patch_blueprint(
    tree: &mut UiTree,
    store: &mut DataStore,
    mounted: &mut MountedBlueprint,
    blueprint: UiBlueprint,
) -> Result<(), BlueprintError> {
    let program = Program::compile(blueprint)?;
    let tokens = theme_tokens(&program, &mounted.themes)?;
    let mut draft = store.draft();
    let mut retained = mounted.tokens.clone();
    install_tokens(
        &mut draft,
        mounted.namespace.as_ref(),
        tokens,
        &mut retained,
    );
    let language = draft.sync_localizer();
    let computed = program.install(&mut draft, mounted.namespace.as_ref(), &mounted.computed)?;
    draft.settle();
    let (desired, watched) = expand(
        &program,
        &mut draft,
        mounted.namespace.as_ref(),
        &mounted.themes,
        &mounted.template,
    )?;
    store.publish(draft);
    if let Some((direction, locale)) = language {
        tree.set_root_language(direction, locale);
    }
    mounted.reconcile(tree, store, mounted.root, desired);
    mounted.program = program;
    mounted.computed = computed;
    mounted.tokens = retained;
    mounted.watched = watched;
    store.flush(tree);
    Ok(())
}

fn refresh_node(tree: &mut UiTree, store: &mut DataStore, id: NodeId, node: &MountedNode) {
    let mut winners: SmallVec<[&Property; 12]> = SmallVec::new();
    for property in &node.props {
        if !node.state.contains(property.state) {
            continue;
        }
        if let Some(winner) = winners
            .iter_mut()
            .find(|winner| winner.name == property.name)
        {
            if property.priority >= winner.priority {
                *winner = property;
            }
        } else {
            winners.push(property);
        }
    }
    let mut look = Appearance::new(&node.tag);
    let mut bindings = Vec::new();
    for prop in winners {
        if node.active.iter().any(|(name, _)| *name == prop.name) {
            continue;
        }
        match &prop.value {
            Input::Literal(value) => look.write(&prop.name, value),
            Input::Bound(expr) => {
                look.write(&prop.name, &store.evaluate(expr));
                bindings.push((prop.name.clone(), expr.clone()));
            }
            Input::Declaration(_) => {}
        }
    }
    for (name, value) in &node.active {
        look.write(name, value);
    }
    if !tree.is_text_editing(id) {
        tree.set_kind(id, look.kind).expect("mounted node");
    }
    tree.set_style(id, look.style).expect("mounted node");
    if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
        tree.set_text_style(id, look.text).expect("mounted node");
    }
    store.replace_bindings(id, bindings);
}

fn normalized<'a>(tag: &str, prop: &'a str) -> &'a str {
    match prop {
        "bg" => "background",
        "text" | "label" if matches!(tag, "text" | "button" | "text_input" | "text-input") => {
            "value"
        }
        "atlas" => "texture",
        _ => prop,
    }
}

fn default_kind(tag: &str) -> NodeKind {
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

struct Appearance {
    kind: NodeKind,
    style: NodeStyle,
    text: TextStyle,
}

impl Appearance {
    fn new(tag: &str) -> Self {
        Self {
            kind: default_kind(tag),
            style: NodeStyle {
                overflow: if matches!(tag, "scroll_view" | "scroll-view") {
                    Overflow::Scroll
                } else {
                    Overflow::Visible
                },
                focusable: matches!(
                    tag,
                    "button" | "text_input" | "text-input" | "toggle" | "dropdown" | "drag_number"
                ),
                ..NodeStyle::default()
            },
            text: TextStyle {
                direction: TextDirection::Inherit,
                ..TextStyle::default()
            },
        }
    }

    fn write(&mut self, name: &str, value: &UiValue) {
        self.kind.apply_property(name, value);
        self.style.apply_property(name, value);
        self.text.apply_property(name, value);
    }
}

#[cfg(test)]
mod tests {
    use std::{fmt::Write as _, time::Instant};

    use fret_core::{ChangeSource, DirtyFlags, EditPhase, ValueEdit, layout::Direction};
    use fret_render::Color;

    use super::*;
    use crate::{
        blueprint::parse_blueprint,
        i18n::{L10nRequest, Localizer},
    };

    fn row(id: i64, label: &str) -> UiValue {
        UiValue::Object(
            [
                (SmolStr::new("id"), UiValue::I64(id)),
                ("label".into(), UiValue::Str(label.into())),
            ]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>()
            .into(),
        )
    }

    #[test]
    fn keyed_flow_and_slot_projection_preserve_identity_after_reorder() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let rows = store.path("rows");
        let flag = store.key::<bool>("visible");
        store.set(rows, UiValue::List([row(1, "a"), row(2, "b")].into()));
        store.set_typed(flag, true);
        let source = r#"
            template "Card" { box { slot "title"; } }
            template "Main" {
                if "{visible}" {
                    for item="row" in="{rows}" key="id" {
                        use "Card" row="shadow" { slot "title" { text value="{row.label}"; } }
                    }
                }
            }
        "#;
        let mut mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
        )
        .unwrap();
        let [a, b] = tree.children(mount.root()).try_into().unwrap();
        let [a_label, b_label] = [a, b].map(|parent| tree.children(parent)[0]);
        tree.set_focus(Some(b_label));
        store.set(rows, UiValue::List([row(2, "changed"), row(1, "a")].into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(mount.root()), &[b, a]);
        assert_eq!(tree.children(a), &[a_label]);
        assert_eq!(tree.children(b), &[b_label]);
        assert_eq!(tree.focused(), Some(b_label));
        assert_eq!(tree.kind(b_label), Some(&NodeKind::Text("changed".into())));
        store.set_typed(flag, false);
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.children(mount.root()).is_empty());
        assert_eq!(tree.focused(), None);
    }

    #[test]
    fn selection_binding_refreshes_two_of_ten_thousand_rows() {
        let source = r#"
            template Main {
                for item=row in="{rows}" key=self { box opacity="{selected == row ? 1 : $dim}"; }
            }
            tokens { dim 0.25; }
        "#;
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let rows = store.path("rows");
        let selected = store.path("selected");
        store.set(rows, UiValue::List((0..10_000).map(UiValue::I64).collect()));
        store.set(selected, UiValue::I64(11));
        let mut mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
        )
        .unwrap();
        let children = tree.children(mount.root());
        let (previous, next) = (children[11], children[9_999]);
        assert_eq!(tree.style(previous).unwrap().opacity, 1.0);
        tree.clear_dirty();
        store.set(selected, UiValue::I64(91));
        store.set(selected, UiValue::F64(9_999.0));
        let stats = mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (2, 2));
        assert_eq!(tree.dirty_nodes(), &[previous, next]);
        assert_eq!(tree.dirty_flags(next), DirtyFlags::PAINT);
        assert_eq!(tree.style(previous).unwrap().opacity, 0.25);
        assert_eq!(tree.style(next).unwrap().opacity, 1.0);
        tree.clear_dirty();
        store.set(selected, UiValue::I64(11));
        store.set(selected, UiValue::I64(9_999));
        assert_eq!(
            mount.flush(&mut tree, &mut store).unwrap(),
            FlushStats::default()
        );
        assert!(tree.dirty_nodes().is_empty());
    }

    struct Locale(&'static str, Direction);
    impl Localizer for Locale {
        fn revision(&self) -> u64 {
            0
        }
        fn locale(&self) -> &str {
            self.0
        }
        fn direction(&self) -> Direction {
            self.1
        }
        fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
            if request.key != "title" {
                return false;
            }
            out.push_str(self.0);
            true
        }
    }

    #[test]
    fn themes_locale_and_transitions_update_only_their_cascade_targets() {
        let source = r##"
            tokens { accent "#ff0000"; }
            theme "dark" { accent "#001122"; }
            theme "contrast" { accent "#ffffff"; }
            style ".accent" { background $accent; }
            style ".active:hover" { background "#00ff00"; transition bg "180ms" ease-out; }
            template "Main" {
                box class="accent active"
                box class="accent" theme="dark"
                box class="accent active" bg="#0000ff"
                text value=(t)"title" fallback="Fallback"
            }
        "##;
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
        )
        .unwrap();
        let [active, scoped, inline, title] = tree.children(mount.root()).try_into().unwrap();
        assert_eq!(tree.kind(title), Some(&NodeKind::Text("Fallback".into())));
        let scoped_color = Color::from_srgb8(0x00, 0x11, 0x22, 255);
        assert_eq!(tree.style(scoped).unwrap().background, scoped_color);
        tree.clear_dirty();
        mount
            .set_themes(&mut tree, &mut store, ["dark".into(), "contrast".into()])
            .unwrap();
        assert_eq!(tree.style(active).unwrap().background, Color::WHITE);
        assert_eq!(tree.style(scoped).unwrap().background, scoped_color);
        assert_eq!(tree.dirty_nodes(), &[active]);
        assert_eq!(tree.dirty_flags(active), DirtyFlags::PAINT);
        assert!(
            mount
                .style_declarations(active, "transition")
                .next()
                .is_none()
        );
        for id in [active, inline] {
            tree.set_pseudo_state(id, PseudoState::HOVERED, true);
        }
        mount.flush(&mut tree, &mut store).unwrap();
        let declaration = mount
            .style_declarations(active, "transition")
            .next()
            .unwrap();
        assert_eq!(declaration[1].value, PropExpr::Literal(UiValue::F64(180.0)));
        assert_eq!(declaration[2].as_str(), Some("ease-out"));
        assert_eq!(
            tree.style(active).unwrap().background,
            Color::from_srgb8(0, 255, 0, 255)
        );
        assert_eq!(
            tree.style(inline).unwrap().background,
            Color::from_srgb8(0, 0, 255, 255)
        );
        assert!(mount.set_transition_value(
            &mut tree,
            &mut store,
            inline,
            "background",
            Some(UiValue::Color(Color::WHITE))
        ));
        assert_eq!(tree.style(inline).unwrap().background, Color::WHITE);
        assert!(mount.set_transition_value(&mut tree, &mut store, inline, "background", None));
        assert_eq!(
            tree.style(inline).unwrap().background,
            Color::from_srgb8(0, 0, 255, 255)
        );
        store.set_localizer(Box::new(Locale("ar", Direction::Rtl)));
        tree.clear_dirty();
        assert_eq!(
            mount
                .flush(&mut tree, &mut store)
                .unwrap()
                .bindings_evaluated,
            1
        );
        assert_eq!(tree.dirty_nodes(), &[mount.root(), title]);
        assert_eq!(
            (tree.root_direction(), tree.root_locale()),
            (Direction::Rtl, Some("ar"))
        );
        assert_eq!(tree.kind(title), Some(&NodeKind::Text("ar".into())));
    }

    #[test]
    fn hot_reload_of_500_nodes_keeps_focus_and_state() {
        let document = |width| {
            let mut source = format!(
                "state tab initial\ncomputed current tab\ntemplate Main {{\n box id=root width={width} {{\n"
            );
            for index in 0..500 {
                writeln!(
                    source,
                    "text_input id=\"row{index}\" bind:value=\"{{tab}}\" commit=\"enter\""
                )
                .unwrap();
            }
            source.push_str(" }\n}\n");
            source
        };
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&document(240)).unwrap(),
            "Main",
        )
        .unwrap();
        let panel = tree.children(mounted.root())[0];
        let children = tree.children(panel).to_vec();
        let focused = children[250];
        tree.set_focus(Some(focused));
        let edit = |trigger| ValueEdit {
            value: UiValue::Str("saved".into()),
            phase: EditPhase::Commit,
            trigger,
            source_kind: ChangeSource::Keyboard,
        };
        assert!(!tree.edit_bound_value(focused, "value", edit(CommitPolicy::Change)));
        assert!(tree.edit_bound_value(focused, "value", edit(CommitPolicy::Enter)));
        assert!(store.drain_actions(&mut tree).is_empty());
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.kind(focused), Some(&NodeKind::Text("saved".into())));
        tree.set_text_editing(focused, true);
        tree.set_text(focused, "draft").unwrap();
        let tab = store.find_path("tab").unwrap();
        let mut samples = Vec::new();
        for step in 0..20 {
            let source = document(300 + step % 2);
            let start = Instant::now();
            patch_blueprint(
                &mut tree,
                &mut store,
                &mut mounted,
                parse_blueprint(&source).unwrap(),
            )
            .unwrap();
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        let p95 = samples[18];
        eprintln!(
            "500-node reload, including KDL parsing: median {:?}, p95 {p95:?}",
            (samples[9] + samples[10]) / 2
        );
        if !cfg!(debug_assertions) {
            assert!(p95.as_secs_f64() < 0.016);
        }
        assert_eq!(tree.children(panel), &children);
        assert_eq!(tree.focused(), Some(focused));
        assert_eq!(tree.kind(focused), Some(&NodeKind::Text("draft".into())));
        assert_eq!(store.get(tab), Some(&UiValue::Str("saved".into())));
        assert_eq!(store.origin(tab), Some(PathOrigin::Local));
        assert_eq!(mounted.source_span(focused).unwrap().file_id, 0);
        let error = parse_blueprint(r##"style ".invalid" { background "#wrong"; }"##).unwrap_err();
        assert!(error.span().start > 0 && error.span().len > 0);
        let invalid_reload = r#"
            state discarded duplicate
            computed current discarded
            template Main { if "{current}" { box; } }
        "#;
        let error = patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(invalid_reload).unwrap(),
        )
        .unwrap_err();
        let SourceSpan { start, len, .. } = error.span();
        assert_eq!(invalid_reload[start..start + len].trim(), r#""{current}""#);
        assert!(store.find_path("discarded").is_none());
        assert_eq!(tree.children(panel), &children);
        assert_eq!(tree.focused(), Some(focused));
        let latest = UiValue::Str("latest".into());
        store.set(tab, latest.clone());
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            store.get(store.find_path("current").unwrap()),
            Some(&latest)
        );
        assert_eq!(
            tree.kind(children[0]),
            Some(&NodeKind::Text("latest".into()))
        );
        assert_eq!(tree.kind(focused), Some(&NodeKind::Text("draft".into())));
        tree.set_text_editing(focused, false);
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.kind(focused), Some(&NodeKind::Text("latest".into())));
    }
}
