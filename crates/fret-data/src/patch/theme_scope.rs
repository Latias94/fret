use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::sync::Arc;

use fret_core::{NodeId, TreeId};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::expand::{Expansion, FrameRef, Scope, projected_content};
use super::{CompiledModule, InstanceId, Property, PropertyValue, is_flow};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed, PropExpr, SourceSpan as Span,
    SpanCheck, UiBlueprint, invalid, namespace_segment,
};
use crate::expr::CompiledExpr as Expr;
use crate::sandbox::{Checked, SandboxLimit};
use crate::store::{Computed, DataStore};
use crate::value::{MountId, PathId, PathOrigin, UiValue, is_system_token};

#[derive(Clone, Debug, Default)]
pub(super) struct ThemeScope(Option<Arc<ThemeFrame>>);

#[derive(Debug)]
struct ThemeFrame {
    id: InstanceId,
    parent: ThemeScope,
    named: Arc<[SmolStr]>,
    tokens: FxHashMap<SmolStr, PathId>,
}

impl PartialEq for ThemeScope {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}

impl ThemeScope {
    fn id(&self) -> Option<InstanceId> {
        self.0.as_ref().map(|frame| frame.id)
    }

    fn frames(&self) -> impl Iterator<Item = &ThemeFrame> {
        std::iter::successors(self.0.as_deref(), |frame| frame.parent.0.as_deref())
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.frames()
            .flat_map(|frame| frame.named.iter().rev().map(SmolStr::as_str))
    }

    pub(super) fn find_path(
        &self,
        store: &DataStore,
        namespace: &MountId,
        name: &str,
    ) -> Option<PathId> {
        self.frames()
            .find_map(|frame| frame.tokens.get(name).copied())
            .or_else(|| {
                store.find_path(&namespace.qualify(&theme_token_name(self.id()?, "named", name)))
            })
            .or_else(|| store.find_path(&namespace.qualify(name)))
    }
}

fn theme_token_name(scope: InstanceId, layer: &str, name: &str) -> SmolStr {
    format_smolstr!("$theme::{}::{layer}::{name}", scope.0)
}

/// Authored opener paths and guard results for one expansion of a template, row, or slot.
#[derive(Debug)]
pub(super) struct ThemeLinks<'a> {
    root: FrameRef<'a, Scope<'a>>,
    nodes: &'a [Node],
    skip_named_slots: bool,
    index: OnceCell<OpenerIndex>,
    resolved: RefCell<FxHashMap<SmolStr, Option<ThemeScope>>>,
    conditions: RefCell<FxHashMap<(usize, Option<InstanceId>), bool>>,
}

impl<'a> ThemeLinks<'a> {
    pub(super) fn new(
        root: FrameRef<'a, Scope<'a>>,
        nodes: &'a [Node],
        skip_named_slots: bool,
    ) -> Self {
        Self {
            root,
            nodes,
            skip_named_slots,
            index: OnceCell::new(),
            resolved: RefCell::default(),
            conditions: RefCell::default(),
        }
    }

    pub(super) fn condition(&self, entry: &Entry, theme: &ThemeScope) -> Option<bool> {
        let key = (std::ptr::from_ref(entry).addr(), theme.id());
        self.conditions.borrow().get(&key).copied()
    }

    pub(super) fn remember_condition(&self, entry: &Entry, theme: &ThemeScope, value: bool) {
        let key = (std::ptr::from_ref(entry).addr(), theme.id());
        self.conditions.borrow_mut().insert(key, value);
    }
}

#[derive(Debug, Default)]
struct OpenerIndex {
    targets: FxHashMap<SmolStr, SmallVec<[usize; 1]>>,
    steps: Vec<OpenerStep>,
}

#[derive(Debug)]
struct OpenerStep {
    child: usize,
    parent: Option<usize>,
    previous_branch: Option<usize>,
    can_prepare: bool,
}

impl OpenerIndex {
    fn visit(
        &mut self,
        program: &CompiledModule,
        nodes: &[Node],
        parent: Option<usize>,
        skip_named_slots: bool,
    ) {
        let mut branch = None;
        for (child, node) in nodes.iter().enumerate() {
            let tag = node.tag.as_str();
            if !projected_content(node) || skip_named_slots && node.slot_input() {
                continue;
            }
            let previous_branch = branch.take().filter(|_| matches!(tag, "else-if" | "else"));
            if matches!(tag, "for" | "use" | "slot") {
                continue;
            }
            let index = self.steps.len();
            if matches!(tag, "if" | "else-if") {
                branch = Some(index);
            }
            let can_prepare = node.prop("anchor").is_none()
                && parent.is_none_or(|parent| self.steps[parent].can_prepare);
            self.steps.push(OpenerStep {
                child,
                parent,
                previous_branch,
                can_prepare,
            });
            if !is_flow(tag)
                && let Some(id) = node.authored_id().filter(|name| !name.is_empty())
            {
                self.targets.entry(id.into()).or_default().push(index);
            }
            if !program.has_checked_scope(tag) {
                self.visit(program, &node.children, Some(index), false);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ThemeTokens {
    frames: FxHashMap<InstanceId, ThemeScope>,
    rules: FxHashMap<SmolStr, ThemeScope>,
    pending: FxHashMap<PathId, Option<Computed>>,
    pending_span: Option<Span>,
    computed: Option<usize>,
    derived: usize,
}

impl CompiledModule {
    pub(super) fn validate_token_imports(&self) -> Parsed<()> {
        if !self.source.has_linked_tokens() {
            return Ok(());
        }
        fn visit(
            program: &CompiledModule,
            node: &Node,
            inherited: &FxHashSet<SmolStr>,
        ) -> Parsed<()> {
            let mut lexical = Cow::Borrowed(inherited);
            if node.tag != "theme" {
                for block in node.children.iter().filter(|child| child.tag == "tokens") {
                    lexical
                        .to_mut()
                        .extend(block.children.iter().map(|token| token.tag.clone()));
                }
            }
            if let Some(names) = program.linked_themes(node) {
                for name in names.iter() {
                    lexical
                        .to_mut()
                        .extend(program.themes[name].tokens.keys().cloned());
                }
            }
            for entry in node.entries.iter() {
                let check = |name: &str| {
                    if !program.source.known_token(name)
                        || lexical.contains(name)
                        || visible_token_name(&program.source, entry.span, name).is_some()
                    {
                        return Ok(());
                    }
                    Err(invalid(
                        entry.span,
                        format!("token `{name}` is outside the module's import visibility"),
                    ))
                };
                if let PropExpr::Token(name) = &entry.value {
                    check(name)?;
                } else if let Some(expr) = program.expression(entry) {
                    for name in expr
                        .dependencies()
                        .filter_map(|id| program.symbols.resolve(id))
                        .filter(|name| name.starts_with('$'))
                    {
                        check(name)?;
                    }
                }
            }
            for child in &node.children {
                visit(program, child, &lexical)?;
            }
            Ok(())
        }
        self.source
            .declarations
            .iter()
            .try_for_each(|node| visit(self, node, &FxHashSet::default()))
    }

    pub(super) fn register_system_theme(&mut self, name: &SmolStr, node: &Node) -> Parsed<()> {
        let contrast = if let Some(entry) = node.prop("high-contrast") {
            entry.need(
                entry.literal().and_then(|value| value.as_bool()),
                "high-contrast requires a literal boolean",
            )?
        } else {
            false
        };
        let Some(slot) = (match node.prop("color-scheme") {
            Some(entry) => {
                entry
                    .span
                    .ensure(!contrast, "high-contrast requires its own theme layer")?;
                Some(match entry.as_str() {
                    Some("light") => &mut self.color_schemes[0],
                    Some("dark") => &mut self.color_schemes[1],
                    _ => return Err(invalid(entry.span, "color-scheme must be light or dark")),
                })
            }
            None if contrast => Some(&mut self.high_contrast),
            None => None,
        }) else {
            return Ok(());
        };
        node.span.ensure(
            self.sandbox.is_none(),
            "system theme selection is host-owned",
        )?;
        node.span
            .ensure(slot.is_none(), "duplicate system theme selection")?;
        *slot = Some(name.clone());
        Ok(())
    }

    pub(super) fn system_themes(
        &self,
        store: &DataStore,
        (tree, surface): (TreeId, NodeId),
    ) -> [Option<&SmolStr>; 2] {
        let preference = |name| {
            let path = store.surface_environment_path(tree, surface, name)?;
            store.public_value(path)
        };
        let palette = if self.color_schemes.iter().any(Option::is_some) {
            match preference("$env.color-scheme").and_then(UiValue::as_str) {
                Some("light") => self.color_schemes[0].as_ref(),
                Some("dark") => self.color_schemes[1].as_ref(),
                _ => None,
            }
        } else {
            None
        };
        let contrast = self
            .high_contrast
            .as_ref()
            .filter(|_| preference("$env.high-contrast").and_then(UiValue::as_bool) == Some(true));
        [palette, contrast]
    }

    pub(super) fn uses_surface_environment(&self) -> bool {
        self.high_contrast.is_some()
            || self.color_schemes.iter().any(Option::is_some)
            || crate::environment::NAMES
                .iter()
                .any(|name| self.symbols.id(name).is_some())
    }

    pub(super) fn install_tokens(
        &self,
        names: &[SmolStr],
        store: &mut DataStore,
        namespace: &MountId,
        previous: &FxHashSet<PathId>,
    ) -> Checked<FxHashSet<PathId>> {
        let active = self.active_token_entries(names)?;
        let mut seen = FxHashSet::default();
        for (&name, &entry) in &active {
            let path = self.intern(store, Some(namespace), name, PathOrigin::Token, entry.span)?;
            let _ = store.set(path, self.token_literal(entry, &active)?);
            seen.insert(path);
        }
        for &id in previous.difference(&seen) {
            store.reset_source(id);
        }
        Ok(seen)
    }

    pub(super) fn active_token_entries(
        &self,
        names: &[SmolStr],
    ) -> Parsed<FxHashMap<&str, &Entry>> {
        let mut active: FxHashMap<_, _> = self.base.token_entries().collect();
        for name in names {
            for (key, entry) in self.theme(name, Span::default())?.token_entries() {
                if !active.get(key).is_some_and(|previous| {
                    self.source
                        .token_override_shadows(previous.span, entry.span)
                }) {
                    active.insert(key, entry);
                }
            }
        }
        Ok(active)
    }

    pub(super) fn token_alias_target<'a>(
        &self,
        entry: &Entry,
        active: &FxHashMap<&'a str, &'a Entry>,
    ) -> Parsed<Option<(&'a str, &'a Entry)>> {
        let PropExpr::Token(reference) = &entry.value else {
            return Ok(None);
        };
        let canonical = visible_token_name(&self.source, entry.span, reference)
            .map(Cow::Borrowed)
            .unwrap_or_else(|| unbound_token_name(&self.source, entry.span, reference));
        active
            .get_key_value(canonical.as_ref())
            .map(|(&name, &entry)| Some((name, entry)))
            .ok_or_else(|| invalid(entry.span, format!("unknown theme token `{canonical}`")))
    }

    fn token_literal<'a>(
        &self,
        mut entry: &'a Entry,
        active: &FxHashMap<&'a str, &'a Entry>,
    ) -> Parsed<UiValue> {
        let mut seen = FxHashSet::default();
        while let Some((name, next)) = self.token_alias_target(entry, active)? {
            entry
                .span
                .ensure(seen.insert(name), "theme token dependency cycle")?;
            entry = next;
        }
        entry.need(entry.literal(), "expected a token literal")
    }
}

pub(super) fn inline_token(source: &UiBlueprint, node: &Node) -> Parsed<SmolStr> {
    let name = node.tag.strip_prefix('$').unwrap_or(&node.tag);
    node.span.ensure(
        name.split("::")
            .flat_map(|name| name.split('.'))
            .all(namespace_segment),
        "invalid token name",
    )?;
    let name = format_smolstr!("${name}");
    node.span
        .ensure(!is_system_token(&name), "system tokens are read-only")?;
    node.span.ensure(
        node.args().count() == 1 && node.children.is_empty(),
        "expected one token value",
    )?;
    if node.flag("@token-override") {
        return source.token_override(node.span, &name).map(Into::into);
    }
    Ok(visible_token_name(source, node.span, &name).map_or_else(
        || source.qualified_token(node.span.file_id, &name).into(),
        SmolStr::new,
    ))
}

fn visible_token_name<'a>(source: &'a UiBlueprint, span: Span, name: &str) -> Option<&'a str> {
    source
        .token_reference_at(span, name)
        .or_else(|| source.host_palette_token(span, name))
}

fn unbound_token_name<'a>(source: &UiBlueprint, span: Span, name: &'a str) -> Cow<'a, str> {
    if let Some(dependency) = source.dependencies.get(span.file_id as usize) {
        return Cow::Owned(format!(
            "$@unbound:{:?}:{:?}::{name}",
            dependency.uri.as_str(),
            dependency.namespace,
        ));
    }
    source.qualified_token(span.file_id, name)
}

impl Expansion<'_> {
    pub(super) fn theme_scope(
        &mut self,
        scope: &Scope<'_>,
        owner: Option<&Node>,
        body: &[Node],
    ) -> Checked<ThemeScope> {
        let named = owner.and_then(|node| self.program.linked_themes(node));
        let blocks = || body.iter().filter(|node| node.tag == "tokens");
        if named.is_none_or(|names| names.is_empty()) && blocks().next().is_none() {
            return Ok(scope.theme.clone());
        }
        let id = self.theme_instance(scope, owner);
        if let Some(frame) = self.theme_tokens.frames.get(&id) {
            return Ok(frame.clone());
        }
        let mut definitions = FxHashMap::default();
        for node in blocks().flat_map(|block| &block.children) {
            let previous = definitions.insert(
                inline_token(&self.program.source, node)?,
                node.require_arg(0)?,
            );
            node.span
                .ensure(previous.is_none(), "duplicate lexical token")?;
        }
        let mut tokens = FxHashMap::default();
        for (name, entry) in &definitions {
            let path = self.intern_theme_token(id, "inline", name, entry.span)?;
            self.scoped_tokens.insert(path);
            tokens.insert(name.clone(), path);
        }
        let frame = Arc::new(ThemeFrame {
            id,
            parent: scope.theme.clone(),
            named: named.cloned().unwrap_or_default(),
            tokens,
        });
        let theme = ThemeScope(Some(frame.clone()));
        let definition_scope = scope.with_theme(theme.clone());
        for (name, entry) in definitions {
            let expr = self.bind(&definition_scope, entry)?;
            self.queue_scoped_computed(frame.tokens[&name], expr, entry.span)?;
        }
        self.theme_tokens.frames.insert(id, theme.clone());
        Ok(theme)
    }

    pub(super) fn rule_token_scope(
        &mut self,
        scope: &Scope<'_>,
        span: Span,
        blocks: &[Node],
    ) -> Checked<ThemeScope> {
        let address = format_smolstr!(
            "{}:{}:{:?}:{:?}:{}",
            span.file_id,
            span.start,
            scope.theme.id(),
            scope.instance,
            scope.group
        );
        if let Some(theme) = self.theme_tokens.rules.get(&address) {
            return Ok(theme.clone());
        }
        let mut definitions = FxHashMap::default();
        for node in blocks.iter().flat_map(|block| &block.children) {
            let previous = definitions.insert(
                inline_token(&self.program.source, node)?,
                node.require_arg(0)?,
            );
            node.span
                .ensure(previous.is_none(), "duplicate style token")?;
        }
        let mut tokens = FxHashMap::default();
        for (name, entry) in &definitions {
            let path = format_smolstr!("$rule::{address}::{name}");
            let path = self.program.intern(
                self.store,
                Some(self.namespace),
                &path,
                PathOrigin::Token,
                entry.span,
            )?;
            self.scoped_tokens.insert(path);
            tokens.insert(name.clone(), path);
        }
        let frame = Arc::new(ThemeFrame {
            id: InstanceId(crate::store::next_id()),
            parent: scope.theme.clone(),
            named: Arc::default(),
            tokens,
        });
        let theme = ThemeScope(Some(frame.clone()));
        let lexical = scope.with_theme(theme.clone());
        for (name, entry) in definitions {
            let expr = self.bind(&lexical, entry)?;
            self.queue_scoped_computed(frame.tokens[&name], expr, entry.span)?;
        }
        self.theme_tokens.rules.insert(address, theme.clone());
        Ok(theme)
    }

    pub(super) fn queue_scoped_computed(
        &mut self,
        path: PathId,
        expr: Expr,
        span: Span,
    ) -> Checked<()> {
        let limit = self.program.string_limit();
        if limit.is_some()
            && (expr.dependencies().next().is_some()
                || self.store.origin(path) == Some(PathOrigin::Local))
        {
            let count = self.theme_tokens.computed.get_or_insert_with(|| {
                self.program
                    .definitions
                    .iter()
                    .filter(|definition| definition.computed)
                    .count()
            });
            *count += 1;
            self.program
                .check_limit(SandboxLimit::Computed, *count, span)?;
        }
        self.theme_tokens.pending_span.get_or_insert(span);
        let mut computed = Computed::new(expr, limit, span);
        computed.authored = self.store.origin(path) == Some(PathOrigin::Local);
        self.theme_tokens.pending.insert(path, Some(computed));
        Ok(())
    }

    fn intern_theme_token(
        &mut self,
        scope: InstanceId,
        layer: &str,
        name: &str,
        span: Span,
    ) -> Checked<PathId> {
        // The mount namespace already belongs to one tree and presenting surface.
        let qualified = theme_token_name(scope, layer, name);
        self.program.intern(
            self.store,
            Some(self.namespace),
            &qualified,
            PathOrigin::Token,
            span,
        )
    }

    pub(super) fn token_path(
        &mut self,
        scope: &ThemeScope,
        name: &str,
        span: Span,
    ) -> Checked<PathId> {
        let program = self.program;
        let linked = visible_token_name(&program.source, span, name);
        if scope.id().is_some() {
            let lexical = linked
                .map(Cow::Borrowed)
                .unwrap_or_else(|| program.source.qualified_token(span.file_id, name));
            if let Some(path) = scope
                .frames()
                .find_map(|frame| frame.tokens.get(lexical.as_ref()))
            {
                return Ok(*path);
            }
        }
        let canonical = linked
            .map(Cow::Borrowed)
            .unwrap_or_else(|| unbound_token_name(&program.source, span, name));
        let name = canonical.as_ref();
        let named = || scope.names().filter_map(|name| program.themes.get(name));
        if let Some(owner) = scope.frames().next() {
            let themes = self.themes;
            let mount = || {
                themes
                    .iter()
                    .rev()
                    .filter_map(|name| program.themes.get(name))
            };
            let inherited = |name: &str| {
                mount()
                    .chain(std::iter::once(&program.base))
                    .find_map(|layer| layer.tokens.get(name))
            };
            let local = named()
                .find_map(|layer| layer.tokens.get(name))
                .filter(|entry| {
                    !inherited(name).is_some_and(|previous| {
                        program
                            .source
                            .token_override_shadows(previous.span, entry.span)
                    })
                });
            // Resolve inherited aliases against the active named layers as well.
            if let Some(entry) = local.or_else(|| {
                inherited(name).filter(|entry| matches!(entry.value, PropExpr::Token(_)))
            }) {
                let id = self.intern_theme_token(owner.id, "named", name, span)?;
                if self.scoped_tokens.insert(id) {
                    let scope = Scope::for_theme(scope.clone());
                    let expr = self.bind(&scope, entry)?;
                    self.theme_tokens.pending_span.get_or_insert(entry.span);
                    self.theme_tokens.pending.insert(
                        id,
                        Some(Computed::new(expr, self.program.string_limit(), entry.span)),
                    );
                }
                return Ok(id);
            }
        }
        program.intern(
            self.store,
            Some(self.namespace),
            name,
            PathOrigin::Token,
            span,
        )
    }

    pub(super) fn opener_theme(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        anchor: &str,
    ) -> Checked<ThemeScope> {
        let inherited = || scope.theme.clone();
        let Some(links) = scope.theme_links.as_deref() else {
            return Ok(inherited());
        };
        if node.authored_id() == Some(anchor) {
            return Ok(inherited());
        }
        if let Some(prepared) = links.resolved.borrow().get(anchor) {
            return Ok(prepared.clone().unwrap_or_else(inherited));
        }
        let index = links.index.get_or_init(|| {
            let mut index = OpenerIndex::default();
            index.visit(self.program, links.nodes, None, links.skip_named_slots);
            index
        });
        let Some((name, candidates)) = index.targets.get_key_value(anchor) else {
            return Ok(inherited());
        };
        let mut theme = None;
        for &target in candidates {
            if !index.steps[target].can_prepare {
                theme = None;
                break;
            }
            if let Some(opened) = self.prepare_opener(links, index, target)? {
                if theme.is_some() {
                    theme = None;
                    break;
                }
                theme = Some(opened);
            }
        }
        links
            .resolved
            .borrow_mut()
            .insert(name.clone(), theme.clone());
        Ok(theme.unwrap_or_else(inherited))
    }

    fn prepare_opener(
        &mut self,
        links: &ThemeLinks<'_>,
        index: &OpenerIndex,
        target: usize,
    ) -> Checked<Option<ThemeScope>> {
        let ancestry: SmallVec<[_; 8]> =
            std::iter::successors(Some(target), |&step| index.steps[step].parent).collect();
        let mut theme = links.root.theme.clone();
        let mut nodes = links.nodes;
        for step in ancestry.into_iter().rev() {
            let step = &index.steps[step];
            let mut scope = links.root.with_theme(theme);
            scope.theme_links = Some(FrameRef::Borrowed(links));
            let preceding: SmallVec<[_; 4]> =
                std::iter::successors(step.previous_branch, |&step| {
                    index.steps[step].previous_branch
                })
                .collect();
            for branch in preceding.into_iter().rev() {
                if self.condition(&scope, nodes[index.steps[branch].child].require_arg(0)?)? {
                    return Ok(None);
                }
            }
            let node = &nodes[step.child];
            if matches!(node.tag.as_str(), "if" | "else-if")
                && !self.condition(&scope, node.require_arg(0)?)?
            {
                return Ok(None);
            }
            if let Some(guard) = node.prop("when")
                && !self.condition(&scope, guard)?
            {
                return Ok(None);
            }
            nodes = &node.children;
            theme = self.theme_scope(&scope, Some(node), nodes)?;
        }
        Ok(Some(theme))
    }

    pub(super) fn settle_theme_reads(&mut self, expr: &Expr) -> Checked<()> {
        if !self.theme_tokens.pending.is_empty()
            && expr
                .dependencies()
                .any(|path| self.theme_tokens.pending.contains_key(&path))
        {
            self.settle_theme_tokens()?;
        }
        Ok(())
    }

    pub(super) fn settle_theme_properties(&mut self, props: &[Property]) -> Checked<()> {
        if !self.theme_tokens.pending.is_empty()
            && props.iter().any(|Property(name, value, ..)| {
                let PropertyValue::Bound(expr) = value else {
                    return false;
                };
                let read_now = self.program.selector_attrs.contains(name)
                    || name.starts_with("class:")
                    || matches!(name.as_str(), "class" | "@caller-class" | "part")
                    || self.program.rtl_rules && name == "direction";
                read_now
                    && expr
                        .dependencies()
                        .any(|path| self.theme_tokens.pending.contains_key(&path))
            })
        {
            self.settle_theme_tokens()?;
        }
        Ok(())
    }

    pub(super) fn settle_theme_tokens(&mut self) -> Checked<()> {
        if !self.theme_tokens.pending.is_empty() {
            let pending = std::mem::take(&mut self.theme_tokens.pending);
            let span = self.theme_tokens.pending_span.take().unwrap_or_default();
            self.store
                .replace_computed_internal(pending)
                .map_err(|error| invalid(span, error.to_string()))?;
            self.theme_tokens.derived += self.store.settle(Some(&self.scoped_tokens))?;
        }
        Ok(())
    }

    pub(super) fn finish_theme_tokens(&mut self, retired: &[PathId]) -> Checked<usize> {
        self.theme_tokens
            .pending
            .extend(retired.iter().map(|&path| (path, None)));
        self.settle_theme_tokens()?;
        Ok(self.theme_tokens.derived)
    }
}
