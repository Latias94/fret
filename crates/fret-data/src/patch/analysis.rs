use std::{collections::BTreeSet, rc::Rc};

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    CompiledModule, Template,
    expand::{
        CallProperty, PropertyWinner, call_properties, element_declarations, forwards_rest,
        projected_content, projected_slot,
    },
    is_flow,
    style::Rule,
    theme_scope::inline_token,
    validation,
};
use crate::{
    BlueprintEntry as Entry, BlueprintError, BlueprintNode as Node, PropExpr, SourceSpan, UiValue,
    blueprint::parameter_name,
    value::{is_asset_path, is_system_token},
};

/// Diagnostics from project checks that do not need to run while mounting or reconciling UI.
#[derive(Debug, Default)]
pub struct StaticAnalysis {
    pub errors: Vec<BlueprintError>,
    pub warnings: Vec<BlueprintError>,
}

impl CompiledModule {
    pub fn analyze(&self) -> StaticAnalysis {
        self.analyze_with_tokens(std::iter::empty())
    }

    /// Checks a library with additional canonical tokens from its companion palette documents.
    pub fn analyze_with_tokens<'a>(
        &self,
        palette_tokens: impl IntoIterator<Item = &'a str>,
    ) -> StaticAnalysis {
        let mut available: FxHashSet<_> = self
            .base
            .tokens
            .keys()
            .cloned()
            .chain(palette_tokens.into_iter().map(SmolStr::new))
            .collect();
        if let [Some(light), Some(dark)] = &self.color_schemes {
            available.extend(
                self.themes[light]
                    .tokens
                    .keys()
                    .filter(|name| self.themes[dark].tokens.contains_key(*name))
                    .cloned(),
            );
        }
        let mut rules: Vec<_> = self
            .base
            .sheet
            .rules
            .iter()
            .map(|rule| (None, rule))
            .chain(self.themes.iter().flat_map(|(theme, layer)| {
                layer
                    .sheet
                    .rules
                    .iter()
                    .map(|rule| (Some(theme.as_str()), rule))
            }))
            .collect();
        rules.sort_unstable_by_key(|(_, rule)| (rule.span.file_id, rule.span.start));
        let mut analysis = ProjectAnalysis {
            module: self,
            available,
            rules,
            used_styles: FxHashSet::default(),
            checked_styles: FxHashSet::default(),
            visited: FxHashSet::default(),
            missing: FxHashSet::default(),
            result: StaticAnalysis {
                errors: validation::validate_properties(self)
                    .into_iter()
                    .map(|error| self.source.attach_error_source(error))
                    .collect(),
                warnings: Vec::new(),
            },
        };
        let mut callees = FxHashSet::default();
        for node in self.source.declarations("template") {
            analysis.collect_callees(&node.children, &mut callees);
        }
        let root = Scope::default();
        for (index, node) in self.source.declarations.iter().enumerate() {
            if node.tag == "template" && !callees.contains(&index) {
                analysis.template(index, &root);
            }
        }
        for node in &self.source.declarations {
            if node.tag != "template" {
                analysis.declaration(node, &root.lexical);
            }
        }
        analysis.result
    }
}

#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct LexicalScope {
    tokens: BTreeSet<SmolStr>,
    themes: BTreeSet<SmolStr>,
}

#[derive(Clone, Default)]
struct Scope<'a> {
    lexical: Rc<LexicalScope>,
    caller: Option<(&'a Node, &'a Self)>,
    forwarded: &'a [CallProperty<'a, ()>],
    caller_classes: &'a [(&'a Entry, ())],
    merged: &'a [CallProperty<'a, ()>],
    checked_scope: bool,
}

impl<'a> Scope<'a> {
    fn children(&self, lexical: Rc<LexicalScope>) -> Self {
        Self {
            lexical,
            caller: self.caller,
            checked_scope: self.checked_scope,
            ..Self::default()
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
struct TemplateContext {
    index: usize,
    lexical: Rc<LexicalScope>,
    forwarded: SmallVec<[SourceSpan; 4]>,
    caller_classes: SmallVec<[SourceSpan; 2]>,
    merged: SmallVec<[SourceSpan; 2]>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Activity {
    Never,
    Maybe,
    Always,
}

impl Activity {
    fn inverse(self) -> Self {
        match self {
            Self::Never => Self::Always,
            Self::Maybe => Self::Maybe,
            Self::Always => Self::Never,
        }
    }
}

#[derive(Default)]
struct OpenerCandidates {
    blocked: bool,
    certain: Option<Rc<LexicalScope>>,
    optional: SmallVec<[Rc<LexicalScope>; 1]>,
}

impl OpenerCandidates {
    fn add(&mut self, scope: &Rc<LexicalScope>, activity: Activity, preparable: bool) {
        self.blocked |= !preparable;
        match activity {
            Activity::Always => self.blocked |= self.certain.replace(Rc::clone(scope)).is_some(),
            Activity::Maybe => self.optional.push(Rc::clone(scope)),
            Activity::Never => {}
        }
    }

    fn inherited<'a>(
        &'a self,
        fallback: &'a Rc<LexicalScope>,
    ) -> SmallVec<[&'a Rc<LexicalScope>; 2]> {
        let mut scopes = SmallVec::new();
        if !self.blocked {
            if let Some(opener) = &self.certain {
                scopes.push(opener);
                if self.optional.is_empty() {
                    return scopes;
                }
            } else {
                scopes.extend(&self.optional);
            }
        }
        scopes.push(fallback);
        scopes
    }
}

type Openers<'a> = FxHashMap<&'a str, OpenerCandidates>;

struct ProjectAnalysis<'a> {
    module: &'a CompiledModule,
    available: FxHashSet<SmolStr>,
    rules: Vec<(Option<&'a str>, &'a Rule)>,
    used_styles: FxHashSet<SourceSpan>,
    checked_styles: FxHashSet<SourceSpan>,
    visited: FxHashSet<TemplateContext>,
    missing: FxHashSet<(SourceSpan, SmolStr)>,
    result: StaticAnalysis,
}

impl<'a> ProjectAnalysis<'a> {
    fn callee(&self, call: &Node) -> Option<usize> {
        let name = self
            .module
            .template_name(call.span.file_id, call.name().ok()?);
        self.module.templates.get(&name).and_then(Template::index)
    }

    fn collect_callees(&self, nodes: &[Node], callees: &mut FxHashSet<usize>) {
        for node in nodes {
            if node.tag == "use"
                && let Some(index) = self.callee(node)
            {
                callees.insert(index);
            }
            if !matches!(node.tag.as_str(), "param" | "state" | "tokens" | "on") {
                self.collect_callees(&node.children, callees);
            }
        }
    }

    fn template(&mut self, index: usize, scope: &Scope<'_>) {
        let nodes = &self.module.source.declarations[index].children;
        for param in nodes.iter().filter(|node| node.tag == "param") {
            let supplied = scope.caller.is_some_and(|(call, caller)| {
                call_properties(call, (), caller.forwarded, None).any(|(name, ..)| {
                    !matches!(name, "id" | "key") && param.name().ok() == Some(parameter_name(name))
                })
            });
            if !supplied {
                self.check_entries(param, &scope.lexical, false);
            }
        }
        // Calls with no projected content can share a traversal when their lexical
        // names and forwarded declarations agree.
        if scope
            .caller
            .is_none_or(|(call, _)| call.children.is_empty())
            && !self.visited.insert(TemplateContext {
                index,
                lexical: Rc::clone(&scope.lexical),
                forwarded: scope
                    .forwarded
                    .iter()
                    .map(|(_, entry, _)| entry.span)
                    .collect(),
                caller_classes: scope
                    .caller_classes
                    .iter()
                    .map(|(entry, _)| entry.span)
                    .collect(),
                merged: scope
                    .merged
                    .iter()
                    .map(|(_, entry, _)| entry.span)
                    .collect(),
            })
        {
            return;
        }
        let scope = Scope {
            lexical: self.lexical(&scope.lexical, None, nodes),
            ..scope.clone()
        };
        self.token_blocks(nodes, &scope);
        for state in nodes
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "state" | "computed"))
        {
            self.check_entries(state, &scope.lexical, scope.checked_scope);
        }
        self.body(nodes, &scope, false);
    }

    fn body(&mut self, nodes: &[Node], scope: &Scope<'_>, skip_named_slots: bool) {
        let mut openers = Openers::default();
        if self.module.anchors {
            self.index_openers(
                nodes,
                scope,
                skip_named_slots,
                (Activity::Always, true),
                &mut openers,
            );
        }
        self.walk(nodes, scope, skip_named_slots, &openers);
    }

    fn walk(
        &mut self,
        nodes: &[Node],
        scope: &Scope<'_>,
        skip_named_slots: bool,
        openers: &Openers<'_>,
    ) {
        for provider in nodes.iter().filter(|node| node.tag == "provide") {
            self.check_entries(provider, &scope.lexical, scope.checked_scope);
        }
        let mut remaining = Activity::Always;
        for node in nodes.iter().filter(|node| !skip(node, skip_named_slots)) {
            let tag = node.tag.as_str();
            if let Some(guard) = node.prop("when") {
                self.check_entry(guard, &scope.lexical, scope.checked_scope);
            }
            if matches!(tag, "if" | "else-if")
                && let Some(condition) = node.arg(0)
            {
                self.check_entry(condition, &scope.lexical, scope.checked_scope);
            }
            if self.activity(node, scope, &mut remaining) == Activity::Never {
                continue;
            }
            if is_flow(tag) {
                self.check_entries(node, &scope.lexical, scope.checked_scope);
            }
            match tag {
                "use" => self.call(node, scope),
                "slot" => self.slot(node, scope),
                "if" | "else-if" | "else" | "for" => {
                    let lexical = self.lexical(&scope.lexical, Some(node), &node.children);
                    let flow = Scope {
                        lexical,
                        ..scope.clone()
                    };
                    self.token_blocks(&node.children, &flow);
                    if tag == "for" {
                        self.body(&node.children, &flow, false);
                    } else {
                        self.walk(&node.children, &flow, false, openers);
                    }
                }
                _ => self.element(node, scope, openers),
            }
        }
    }

    fn call(&mut self, call: &Node, caller: &Scope<'_>) {
        let Some(index) = self.callee(call) else {
            return;
        };
        let nodes = &self.module.source.declarations[index].children;
        let rest = nodes.iter().any(forwards_rest);
        let mut forwarded = SmallVec::<[CallProperty<'_, ()>; 4]>::new();
        let mut caller_classes = SmallVec::<[_; 4]>::new();
        for (name, entry, ()) in call_properties(call, (), caller.forwarded, None) {
            if name == "class" {
                caller_classes.push((entry, ()));
            } else if rest
                && (matches!(name, "id" | "key")
                    || !nodes.iter().any(|node| {
                        node.tag == "param" && node.name().ok() == Some(parameter_name(name))
                    }))
            {
                forwarded.push((name, entry, ()));
            }
        }
        caller_classes.extend_from_slice(caller.caller_classes);
        let scope = Scope {
            lexical: self.lexical(&caller.lexical, Some(call), &[]),
            caller: Some((call, caller)),
            forwarded: &forwarded,
            caller_classes: &caller_classes,
            merged: caller.merged,
            checked_scope: false,
        };
        self.template(index, &scope);
    }

    fn slot(&mut self, node: &Node, scope: &Scope<'_>) {
        let projection = scope.caller.and_then(|(call, caller)| {
            let (nodes, owner) =
                projected_slot(&call.children, node.name().ok()?, node.flag("merge-props"))?;
            Some((caller, nodes, owner))
        });
        let (caller, nodes, owner) = projection.unwrap_or((scope, &node.children, Some(node)));
        let mut merged = SmallVec::<[_; 8]>::from_slice(scope.merged);
        if projection.is_some() && node.flag("merge-props") {
            merged.extend(
                node.entries
                    .iter()
                    .filter_map(|entry| Some((crate::blueprint::use_argument(entry)?, entry, ()))),
            );
        }
        let child = Scope {
            caller_classes: scope.caller_classes,
            forwarded: scope.forwarded,
            merged: &merged,
            ..caller.children(self.lexical(&caller.lexical, owner, nodes))
        };
        self.token_blocks(nodes, &child);
        self.body(nodes, &child, owner.is_none());
    }

    fn element(&mut self, node: &Node, parent: &Scope<'_>, openers: &Openers<'_>) {
        let properties = element_declarations(
            node,
            (),
            parent.forwarded,
            parent.caller_classes,
            parent.merged,
        );
        let anchor = properties
            .iter()
            .find(|(name, ..)| *name == "anchor")
            .map(|(_, _, entry, _)| *entry);
        if let Some(entry) = anchor {
            self.check_entry(entry, &parent.lexical, parent.checked_scope);
        }
        let id = anchor
            .and_then(Entry::as_str)
            .and_then(|anchor| anchor.strip_prefix('#'));
        let scopes = id
            .filter(|id| node.authored_id() != Some(*id))
            .and_then(|id| openers.get(id))
            .map_or_else(
                || SmallVec::from_iter([&parent.lexical]),
                |opener| opener.inherited(&parent.lexical),
            );
        for lexical in scopes {
            let lexical = self.lexical(lexical, Some(node), &node.children);
            let mut scope = parent.children(lexical);
            self.token_blocks(&node.children, &scope);
            for entry in node
                .entries
                .iter()
                .filter(|entry| !matches!(entry.name.as_deref(), Some("anchor" | "when")))
            {
                self.check_entry(entry, &scope.lexical, scope.checked_scope);
            }
            self.styles(node, &properties, &scope.lexical);
            for handler in node.children.iter().filter(|node| node.tag == "on") {
                self.check_tree(handler, &scope.lexical, scope.checked_scope);
            }
            if self.module.has_checked_scope(&node.tag)
                && properties.iter().any(|(name, ..)| *name == "checked")
            {
                scope.checked_scope = true;
                self.body(&node.children, &scope, false);
            } else {
                self.walk(&node.children, &scope, false, openers);
            }
        }
    }

    fn index_openers<'body>(
        &self,
        nodes: &'body [Node],
        scope: &Scope<'_>,
        skip_named_slots: bool,
        (active, preparable): (Activity, bool),
        openers: &mut Openers<'body>,
    ) {
        let mut remaining = Activity::Always;
        for node in nodes.iter().filter(|node| !skip(node, skip_named_slots)) {
            let activity = active.min(self.activity(node, scope, &mut remaining));
            if matches!(node.tag.as_str(), "for" | "use" | "slot") {
                continue;
            }
            let preparable = preparable && node.prop("anchor").is_none();
            let lexical = self.lexical(&scope.lexical, Some(node), &node.children);
            if !is_flow(&node.tag)
                && let Some(id) = node.authored_id().filter(|id| !id.is_empty())
            {
                openers
                    .entry(id)
                    .or_default()
                    .add(&lexical, activity, preparable);
            }
            if !self.module.has_checked_scope(&node.tag) {
                self.index_openers(
                    &node.children,
                    &scope.children(lexical),
                    false,
                    (activity, preparable),
                    openers,
                );
            }
        }
    }

    fn activity(&self, node: &Node, scope: &Scope<'_>, remaining: &mut Activity) -> Activity {
        use Activity::{Always, Maybe, Never};
        let condition = |entry| {
            let slot = |name: &str| {
                scope
                    .caller
                    .is_some_and(|(call, _)| projected_slot(&call.children, name, false).is_some())
            };
            match validation::known_value(self.module, entry, slot) {
                Some(UiValue::Bool(true)) => Always,
                Some(UiValue::Bool(false) | UiValue::Null) => Never,
                _ => Maybe,
            }
        };
        let active = match node.tag.as_str() {
            tag @ ("if" | "else-if") => {
                let current = if tag == "if" { Always } else { *remaining };
                let guard = node.arg(0).map_or(Maybe, condition);
                *remaining = current.min(guard.inverse());
                current.min(guard)
            }
            "else" => std::mem::replace(remaining, Always),
            _ => {
                *remaining = Always;
                Always
            }
        };
        active.min(node.prop("when").map_or(Always, condition))
    }

    fn lexical(
        &self,
        parent: &Rc<LexicalScope>,
        owner: Option<&Node>,
        nodes: &[Node],
    ) -> Rc<LexicalScope> {
        let mut scope = Rc::clone(parent);
        if let Some((node, theme)) = owner.and_then(|node| Some((node, node.text("theme")?))) {
            Rc::make_mut(&mut scope).themes.insert(
                self.module
                    .source
                    .canonical_name(node.span.file_id, theme)
                    .into(),
            );
        }
        for token in
            inline_tokens(nodes).filter_map(|node| inline_token(&self.module.source, node).ok())
        {
            Rc::make_mut(&mut scope).tokens.insert(token);
        }
        scope
    }

    fn token_blocks(&mut self, nodes: &[Node], scope: &Scope<'_>) {
        for token in inline_tokens(nodes) {
            self.check_entries(token, &scope.lexical, scope.checked_scope);
        }
    }

    fn styles(&mut self, node: &Node, properties: &[PropertyWinner<'_, ()>], scope: &LexicalScope) {
        for index in 0..self.rules.len() {
            let (theme, rule) = self.rules[index];
            if !rule.visible_in(self.module, node.span.file_id, theme.is_some())
                || !rule.selector.could_match(node, properties)
            {
                continue;
            }
            self.used_styles.insert(rule.span);
            let mut active_mount = None;
            if let Some(theme) = theme.filter(|name| !scope.themes.contains(*name)) {
                if !self
                    .module
                    .color_schemes
                    .iter()
                    .chain([&self.module.high_contrast])
                    .any(|name| name.as_deref() == Some(theme))
                {
                    continue;
                }
                let mut scope = scope.clone();
                scope.themes.insert(theme.into());
                active_mount = Some(scope);
            }
            self.checked_styles.insert(rule.span);
            for (property, _) in &rule.properties {
                self.check_tree(property, active_mount.as_ref().unwrap_or(scope), false);
            }
        }
    }

    fn declaration(&mut self, node: &Node, scope: &LexicalScope) {
        if node.tag == "style" {
            if !node.exported && !self.used_styles.contains(&node.span) {
                let selector = node.name().unwrap_or_default();
                let warning =
                    self.diagnostic(node.span, format!("unused file-private style `{selector}`"));
                self.result.warnings.push(warning);
            }
            if self.checked_styles.contains(&node.span) {
                return;
            }
        }
        if node.tag == "theme"
            && let Ok(name) = node.name()
        {
            let mut scope = scope.clone();
            scope.themes.insert(
                self.module
                    .source
                    .canonical_name(node.span.file_id, name)
                    .into(),
            );
            for node in &node.children {
                self.declaration(node, &scope);
            }
        } else {
            self.check_tree(node, scope, false);
        }
    }

    fn check_tree(&mut self, node: &Node, scope: &LexicalScope, checked_scope: bool) {
        self.check_entries(node, scope, checked_scope);
        for child in &node.children {
            self.check_tree(child, scope, checked_scope);
        }
    }

    fn check_entries(&mut self, node: &Node, scope: &LexicalScope, checked_scope: bool) {
        for entry in &*node.entries {
            self.check_entry(entry, scope, checked_scope);
        }
    }

    fn check_entry(&mut self, entry: &Entry, scope: &LexicalScope, checked_scope: bool) {
        let module = self.module;
        let mut check = |name: &str| {
            if !name.starts_with('$')
                || is_system_token(name)
                || is_asset_path(name)
                || (checked_scope && name == "$self.checked")
            {
                return;
            }
            let canonical = module.source.canonical_token(entry.span.file_id, name);
            let contains = |name: &str| {
                self.available.contains(name)
                    || scope.tokens.contains(name)
                    || scope.themes.iter().any(|theme| {
                        module
                            .themes
                            .get(theme)
                            .is_some_and(|layer| layer.tokens.contains_key(name))
                    })
            };
            if !contains(&canonical)
                && !contains(name)
                && self.missing.insert((entry.span, name.into()))
            {
                let error = self.diagnostic(entry.span, format!("undefined token `{name}`"));
                self.result.errors.push(error);
            }
        };
        if let PropExpr::Token(name) = &entry.value {
            check(name);
        } else if let Some(expr) = module.expression(entry) {
            for access in expr.path_accesses() {
                if let Some(name) = module.symbols.resolve(access.base) {
                    check(name);
                }
            }
        }
    }

    fn diagnostic(&self, span: SourceSpan, message: String) -> BlueprintError {
        self.module
            .source
            .attach_error_source(BlueprintError::new(span, message))
    }
}

fn skip(node: &Node, skip_named_slots: bool) -> bool {
    !projected_content(node) || skip_named_slots && node.slot_input()
}

fn inline_tokens(nodes: &[Node]) -> impl Iterator<Item = &Node> {
    nodes
        .iter()
        .filter(|node| node.tag == "tokens")
        .flat_map(|block| &block.children)
}
