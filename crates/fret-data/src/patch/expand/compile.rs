//! Scoped traversal of executable declarations and template content.

use super::*;
#[cfg(feature = "source")]
use crate::expr::{ExprOptions, PathAccess};
use crate::patch::manifest::ManifestBody;
use fret_core::layout::CalcLengths;

#[derive(Clone, Default)]
struct CompileScope<'a> {
    template_depth: Option<usize>,
    validate: bool,
    locals: SmallVec<[&'a str; 4]>,
    captures: SmallVec<[usize; 4]>,
    kinds: FxHashMap<&'a str, ValueKind>,
    nullable: FxHashSet<&'a str>,
    loops: SmallVec<[(&'a str, &'a Node); 2]>,
}

impl<'a> CompileScope<'a> {
    fn push_capture(&mut self, name: &'a str) {
        self.captures.push(self.locals.len());
        self.locals.push(name);
    }

    fn is_capture(&self, path: &str) -> bool {
        let name = path_head(path);
        self.locals
            .iter()
            .rposition(|local| *local == name)
            .is_some_and(|index| self.captures.contains(&index))
    }

    fn capture(&mut self, name: &'a str, ty: Option<ExprType>) {
        self.push_capture(name);
        self.loops.retain(|(item, _)| *item != name);
        self.kinds
            .insert(name, ty.map_or(ValueKind::Null, |ty| ty.kind));
        self.nullable.remove(name);
        if ty.is_some_and(|ty| ty.nullable) {
            self.nullable.insert(name);
        }
    }
}

enum CompileStep<'a> {
    Block(&'a [Node], usize, bool),
    Siblings(&'a [Node], usize, bool),
    Node(&'a Node, usize),
    Capture(&'a str),
    Project(Box<SlotProjection<'a>>),
    Leave(CompileExit),
    RestoreScope(Box<CompileScope<'a>>),
}

struct SlotProjection<'a> {
    call: usize,
    slot: &'a str,
    aliases: SmallVec<[&'a str; 4]>,
    named: bool,
    node: &'a Node,
    children: &'a [Node],
    depth: usize,
}

struct CompileExit {
    locals: usize,
    captures: usize,
    loops: usize,
    action_scopes: usize,
}

impl CompileExit {
    fn new(scope: &CompileScope<'_>) -> Self {
        Self {
            locals: scope.locals.len(),
            captures: scope.captures.len(),
            loops: scope.loops.len(),
            action_scopes: 0,
        }
    }
}

impl CompiledModule {
    pub(super) fn compile_declaration(
        &mut self,
        source: &UiBlueprint,
        node: &Node,
        index: usize,
        validate: bool,
    ) -> Checked<()> {
        if !matches!(
            node.tag.as_str(),
            "import"
                | "@enum"
                | "@struct"
                | "@style-facts"
                | "@alias"
                | "@const"
                | "@fn"
                | "@context"
        ) {
            let mut body = std::mem::take(&mut self.manifest.bodies[index]);
            if matches!(node.tag.as_str(), "keymap" | "key-context") {
                for keymap in crate::patch::keymap::parse_keymap(node)? {
                    body.action(&keymap.command, keymap.command_span);
                }
                self.manifest.bodies[index] = body;
                return Ok(());
            }
            let mut scope = CompileScope {
                validate,
                ..CompileScope::default()
            };
            self.compile_walk(source, &mut body, &mut scope, CompileStep::Node(node, 1))?;
            self.manifest.bodies[index] = body;
        }
        Ok(())
    }

    pub(super) fn compile_body(
        &mut self,
        source: &UiBlueprint,
        nodes: &[Node],
        index: usize,
        depth: usize,
        validate: bool,
    ) -> Checked<()> {
        if validate {
            let mut params = FxHashSet::default();
            for node in nodes.iter().filter(|node| node.tag == "param") {
                let name = node.name()?;
                node.span.ensure(
                    crate::blueprint::namespace_segment(name) && params.insert(name),
                    "invalid or duplicate template parameter",
                )?;
            }
        }
        validate_flow_keys(nodes)?;
        let mut body = std::mem::take(&mut self.manifest.bodies[index]);
        body.signature(nodes, nodes.iter().any(forwards_rest))?;
        let mut scope = CompileScope {
            template_depth: Some(depth),
            validate,
            ..CompileScope::default()
        };
        for node in nodes
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "param" | "state" | "computed" | "out"))
        {
            let name = node.name()?;
            scope
                .kinds
                .insert(name, declaration_kind(node).unwrap_or(ValueKind::Null));
            if authored_kind(node).is_some_and(|kind| kind.nullable) {
                scope.nullable.insert(name);
            }
        }
        self.compile_walk(
            source,
            &mut body,
            &mut scope,
            CompileStep::Block(nodes, depth, false),
        )?;
        self.manifest.bodies[index] = body;
        Ok(())
    }

    fn compile_entry(&mut self, entry: &Entry, scope: &CompileScope<'_>) -> Checked<()> {
        self.compile_entry_for(entry, scope, false)
    }

    fn compile_entry_for(
        &mut self,
        entry: &Entry,
        #[cfg_attr(not(feature = "source"), allow(unused_variables))] scope: &CompileScope<'_>,
        rich_consumer: bool,
    ) -> Checked<()> {
        if let Token(name) = &entry.value {
            self.check_limit(SandboxLimit::ExprOps, 1, entry.span)?;
            self.symbols.intern(name);
        } else if let Some((mode, text)) = Self::expression_key(entry) {
            let key = (mode, text.clone(), entry.span);
            if !self.expressions.contains_key(&key) {
                entry.span.ensure(
                    !self.portable_expressions,
                    "missing verified expression program",
                )?;
                #[cfg(not(feature = "source"))]
                return Err(invalid(entry.span, "missing verified expression program").into());
                #[cfg(feature = "source")]
                {
                    let source = &self.source;
                    let local = &self.local;
                    let path_kinds = &self.path_kinds;
                    let extern_declarations = &self.externs;
                    let file = entry.span.file_id;
                    let known = |name: &str| {
                        let head = path_head(name);
                        if let Some((_, row)) = scope.loops.iter().rfind(|(item, _)| *item == head)
                        {
                            let kind =
                                row.text("item-type")
                                    .and_then(ValueKind::named)
                                    .or_else(|| {
                                        row.entries
                                            .iter()
                                            .any(|entry| entry.field().starts_with("field:"))
                                            .then_some(ValueKind::Object)
                                    })?;
                            let field = name.strip_prefix(head)?.trim_start_matches('.');
                            return crate::patch::validation::loop_path_kind(row, kind, field);
                        }
                        scope.kinds.get(name).copied().or_else(|| {
                            if let Some(name) =
                                source.local_name(file, name, |key| local.contains(key))
                            {
                                return path_kinds.get(name.as_ref()).copied();
                            }
                            if local.contains(name) {
                                return extern_declarations
                                    .get(name)
                                    .map(|(contract, _)| contract.kind);
                            }
                            path_kinds.get(name).copied()
                        })
                    };
                    let mut prompt_actions = FxHashMap::default();
                    let expr = {
                        let extern_aliases = &self.extern_aliases;
                        let file = entry.span.file_id;
                        let lookup = |name: &str| extern_aliases.get(&(file, SmolStr::new(name)));
                        let declared = |name: &str| {
                            if let Some(kind) = scope.kinds.get(name) {
                                return (*kind != ValueKind::Null)
                                    .then(|| ExprType::new(*kind, scope.nullable.contains(name)));
                            }
                            if let Some((contract, _)) =
                                self.externs.get(lookup(name).map_or(name, SmolStr::as_str))
                            {
                                return Some(ExprType::new(contract.kind, contract.nullable));
                            }
                            if let Some(local) = self
                                .source
                                .local_name(file, name, |key| self.local.contains(key))
                                && let Some(definition) = self
                                    .definitions
                                    .iter()
                                    .find(|definition| definition.name == local.as_ref())
                                && let Some(kind) = definition.kind
                            {
                                return Some(ExprType::new(kind.kind, kind.nullable));
                            }
                            known(name)
                                .filter(|kind| *kind != ValueKind::Null)
                                .map(|kind| ExprType::new(kind, false))
                        };
                        let mut options = ExprOptions {
                            localization: self.source.localization.get(&file).map(Arc::as_ref),
                            ..ExprOptions::default()
                        };
                        if let Some(sandbox) = &self.sandbox {
                            options.max_filter_items = sandbox.policy.limits.max_for_items;
                            options.max_filter_bytes = sandbox.policy.limits.max_string_bytes;
                        }
                        self.type_tables
                            .compile_entry(
                                entry,
                                |path| {
                                    if let Some(name) = path.strip_prefix("@prompt-action:") {
                                        if let Some(action) =
                                            source.declarations("action").find(|action| {
                                                action.span.file_id == file
                                                    && action.arg(0).is_some_and(|id| {
                                                        id.annotation
                                                            .as_deref()
                                                            .or_else(|| id.as_str())
                                                            == Some(name)
                                                    })
                                            })
                                        {
                                            let id = self.symbols.intern(path);
                                            prompt_actions
                                                .insert(id, action.name().expect("indexed action"));
                                            return Ok(PathAccess::whole(id));
                                        }
                                        return Err(crate::expr::PathAccessError::InvalidPath);
                                    }
                                    if matches!(mode, ExprMode::Value)
                                        && (path.starts_with('@')
                                            || path.starts_with('&')
                                            || path.starts_with('$'))
                                    {
                                        return Ok(PathAccess::whole(self.symbols.intern(path)));
                                    }
                                    Ok(PathAccess::resolve(path, |name| {
                                        known(name).or_else(|| {
                                            lookup(name).and_then(|canonical| known(canonical))
                                        })
                                    })?
                                    .map_base(|name| {
                                        self.symbols.intern(
                                            if known(name).is_some() || scope.locals.contains(&name)
                                            {
                                                name
                                            } else {
                                                lookup(name).map_or(name, SmolStr::as_str)
                                            },
                                        )
                                    }))
                                },
                                declared,
                                options,
                                &scope.locals,
                            )?
                            .expect("expression syntax")
                    };
                    let expr = if prompt_actions.is_empty() {
                        expr
                    } else {
                        expr.substitute(&mut |path| {
                            prompt_actions
                                .get(&path)
                                .map_or(Expr::Direct(path), |action| {
                                    Expr::literal(UiValue::from(*action))
                                })
                        })
                    };
                    if self.sandbox.is_some() {
                        self.check_limit(
                            SandboxLimit::ExprOps,
                            expr.op_count(&mut |_| 1),
                            entry.span,
                        )?;
                    }
                    self.expressions.insert(key.clone(), expr);
                }
            }
            if !rich_consumer {
                let expr = &self.expressions[&key];
                entry.span.ensure(
                    !expr.uses_structured_rich_text(),
                    "structured rich text requires a rich_text consumer",
                )?;
                let mut inline = false;
                expr.visit_localizations(|call| inline |= call.inline_count != 0);
                entry
                    .span
                    .ensure(!inline, "inline localization requires a rich_text consumer")?;
            }
        }
        Ok(())
    }

    fn declared_path_kind(&self, file: u32, name: &str) -> Option<ValueKind> {
        let local = self
            .source
            .local_name(file, name, |key| self.local.contains(key));
        if let Some(local) = local {
            return self.path_kinds.get(local.as_ref()).copied();
        }
        if self.local.contains(name) {
            return self.externs.get(name).map(|(contract, _)| contract.kind);
        }
        self.path_kinds.get(name).copied()
    }

    fn compile_operations<'a>(
        &mut self,
        source: &UiBlueprint,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        operations: &'a [Node],
        writes: &mut FxHashSet<PathId>,
    ) -> Checked<()> {
        let local_count = scope.locals.len();
        let capture_count = scope.captures.len();
        for op in operations {
            let check_reads = |program: &Self, entry: &Entry, writes: &FxHashSet<_>| {
                entry.span.ensure(
                    program.expression(entry).is_none_or(|expr| {
                        expr.dependencies().all(|path| {
                            !writes.contains(&path)
                                || program
                                    .symbols
                                    .resolve(path)
                                    .is_some_and(|name| scope.is_capture(name))
                        })
                    }),
                    "handler reads a host path after writing it",
                )
            };
            match op.tag.as_str() {
                "let" => {
                    let value = op.require_arg(1)?;
                    self.compile_entry(value, scope)?;
                    check_reads(self, value, writes)?;
                    body.entry(self, source, value, &scope.locals, None)?;
                    let name = op.name()?;
                    if name != "_" {
                        scope.push_capture(name);
                    }
                }
                "event-if" | "event-match" => {
                    let is_match = op.tag == "event-match";
                    let tests = if is_match {
                        match_tests(op).collect::<SmallVec<[_; 8]>>()
                    } else {
                        smallvec::smallvec![op.require_arg(0)?]
                    };
                    for test in tests {
                        self.compile_entry(test, scope)?;
                        check_reads(self, test, writes)?;
                        body.entry(self, source, test, &scope.locals, None)?;
                    }
                    let original = writes.clone();
                    for branch in &op.children {
                        let mut selected = original.clone();
                        let mut arm_scope = scope.clone();
                        if is_match {
                            self.compile_pattern_scope(branch, &mut arm_scope)?;
                        }
                        self.compile_operations(
                            source,
                            body,
                            &mut arm_scope,
                            &branch.children,
                            &mut selected,
                        )?;
                        writes.extend(selected);
                    }
                }
                "set" | "write-intent" => {
                    op.span.ensure(
                        op.children.is_empty() && op.entries.len() == 2,
                        "expected an event write target and value",
                    )?;
                    let target = events::target(op)?;
                    self.compile_entry(&target, scope)?;
                    let access = self.expression(&target).and_then(Expr::path_access);
                    let value = op.require_arg(1)?;
                    self.compile_entry(value, scope)?;
                    check_reads(self, value, writes)?;
                    if let Some(access) = access {
                        let name = self.symbols.resolve(access.base).unwrap_or_default();
                        target
                            .span
                            .ensure(!scope.is_capture(name), "event capture is read-only")?;
                        let lexical = scope.kinds.contains_key(path_head(name))
                            || scope.locals.contains(&path_head(name));
                        let host = !lexical && self.externs.contains_key(name);
                        let intent = op.tag == "write-intent";
                        op.span.ensure(
                            (!host || intent) && (!intent || host || lexical),
                            "set requires a UI-local route and write_intent requires a host route",
                        )?;
                        if intent {
                            writes.insert(access.base);
                        }
                    }
                    body.set_target(self, source, &target, &scope.locals)?;
                    body.entry(self, source, value, &scope.locals, None)?;
                }
                "emit" => {
                    let named = emit_fields(op).count();
                    let arg = op.prop("arg");
                    op.span.ensure(
                        op.children.is_empty()
                            && op.args().count() == 1
                            && op.entries.len() == 1 + usize::from(arg.is_some()) + named
                            && (named == 0 || arg.is_none()),
                        "emit takes an action and optional payload",
                    )?;
                    let action = op.require_arg(0)?;
                    let forwards_event = template_event(action).is_some();
                    if scope.validate
                        && !self.actions.is_empty()
                        && let Some(name) = action.as_str()
                    {
                        action
                            .span
                            .ensure(self.actions.contains(name), "action is not declared")?;
                    }
                    for entry in op.entries.iter() {
                        if forwards_event && std::ptr::eq(entry, action) {
                            continue;
                        }
                        self.compile_entry(entry, scope)?;
                        check_reads(self, entry, writes)?;
                        body.entry(self, source, entry, &scope.locals, None)?;
                    }
                    if let Some(signature) = action
                        .as_str()
                        .and_then(|name| self.action_signatures.get(name))
                    {
                        let accepts = |entry: &Entry| {
                            if let Some(literal) = crate::patch::validation::constant(self, entry) {
                                if CalcLengths::has_expression_tag(&literal) {
                                    return CalcLengths::expression_text(&literal).is_some_and(
                                        |text| signature.accepts(Some(&UiValue::from(text))),
                                    );
                                }
                                return signature.accepts(Some(&literal));
                            }
                            self.expression(entry)
                                .and_then(|expr| {
                                    expr.static_kind(|id| {
                                        let name = self.symbols.resolve(id)?;
                                        scope
                                            .kinds
                                            .get(name)
                                            .copied()
                                            .or_else(|| {
                                                if scope.locals.contains(&name) {
                                                    return None;
                                                }
                                                self.declared_path_kind(entry.span.file_id, name)
                                            })
                                            .filter(|kind| *kind != ValueKind::Null)
                                    })
                                })
                                .is_none_or(|kind| signature.accepts_kind(kind))
                        };
                        op.span.ensure(
                            signature.accepts_arity(arg.is_some() || named != 0)
                                && arg.is_none_or(accepts),
                            "action payload does not match its signature",
                        )?;
                    }
                    if !forwards_event {
                        body.action_entry(self, source, action, &scope.locals)?;
                    }
                }
                _ => return Err(invalid(op.span, "invalid event operation").into()),
            }
        }
        scope.locals.truncate(local_count);
        scope.captures.truncate(capture_count);
        Ok(())
    }

    fn compile_walk<'a>(
        &mut self,
        source: &'a UiBlueprint,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        first: CompileStep<'a>,
    ) -> Checked<()> {
        use CompileStep::*;
        let mut pending = SmallVec::<[_; 8]>::new();
        pending.push(first);
        while let Some(step) = pending.pop() {
            match step {
                Block(nodes, depth, implicit_slot) => {
                    if nodes.iter().any(|node| node.tag == "consume") {
                        pending.push(RestoreScope(Box::new(scope.clone())));
                    }
                    let mut restore = CompileExit::new(scope);
                    restore.action_scopes =
                        self.enter_compile_block(source, body, scope, nodes, depth)?;
                    pending.push(Leave(restore));
                    pending.push(Siblings(nodes, depth, implicit_slot));
                }
                Siblings(nodes, depth, implicit_slot) => {
                    let lexical = scope.template_depth.is_some();
                    if let Some(index) = nodes.iter().position(|node| {
                        !(lexical && matches!(node.tag.as_str(), "provide" | "consume")
                            || implicit_slot && (node.slot_input() || call_instance_child(node)))
                    }) {
                        let node = &nodes[index];
                        let siblings = &nodes[index + 1..];
                        if !siblings.is_empty() {
                            pending.push(Siblings(siblings, depth, implicit_slot));
                        }
                        if node.tag == "let" {
                            let name = node.name()?;
                            if name != "_" {
                                pending.push(Capture(name));
                            }
                        }
                        pending.push(Node(node, depth));
                    }
                }
                Capture(name) => scope.push_capture(name),
                Node(node, depth) => {
                    if node.tag == "match-arm" {
                        pending.push(RestoreScope(Box::new(scope.clone())));
                        self.compile_pattern_scope(node, scope)?;
                    }
                    if !self.compile_node_entries(source, node, body, scope, depth)? {
                        continue;
                    }
                    if scope.template_depth.is_some() && node.tag == "use" {
                        let callee = self.program_callee(node, scope.validate)?;
                        let call = body.call(self, source, &callee, node, &scope.locals)?;
                        let exports = self.slot_exports(source, &callee)?;
                        if scope.validate {
                            self.validate_element(node)?;
                        }
                        validate_flow_keys(&node.children)?;
                        let mut implicit = false;
                        let first = pending.len();
                        for child in &node.children {
                            if call_instance_child(child) {
                                pending.push(Node(child, depth + 1));
                                continue;
                            }
                            let named = child.slot_input();
                            if !named && std::mem::replace(&mut implicit, true) {
                                continue;
                            }
                            let slot = if named { child.name()? } else { "default" };
                            let aliases = exports
                                .get(slot)
                                .into_iter()
                                .flatten()
                                .map(|name| slot_alias(named.then_some(child), name))
                                .collect();
                            pending.push(Project(Box::new(SlotProjection {
                                call,
                                slot,
                                aliases,
                                named,
                                node: child,
                                children: &node.children,
                                depth: depth + 1,
                            })));
                        }
                        pending[first..].reverse();
                        continue;
                    }
                    let mut restore = CompileExit::new(scope);
                    restore.action_scopes =
                        usize::from(self.enter_compile_node(source, node, body, scope)?);
                    pending.push(Leave(restore));
                    if !node.children.is_empty() {
                        pending.push(Block(&node.children, depth + 1, false));
                    }
                }
                Project(project) => {
                    let SlotProjection {
                        call,
                        slot,
                        aliases,
                        named,
                        node,
                        children,
                        depth,
                    } = *project;
                    let mut restore = CompileExit::new(scope);
                    restore.action_scopes = 1;
                    scope.locals.extend(aliases);
                    body.project_actions(call, slot, restore.locals..scope.locals.len(), named);
                    pending.push(Leave(restore));
                    pending.push(if named {
                        Node(node, depth)
                    } else {
                        Block(children, depth, true)
                    });
                }
                Leave(restore) => {
                    for _ in 0..restore.action_scopes {
                        body.leave_action_scope();
                    }
                    scope.locals.truncate(restore.locals);
                    scope.captures.truncate(restore.captures);
                    scope.loops.truncate(restore.loops);
                }
                RestoreScope(previous) => *scope = *previous,
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn enter_compile_block<'a>(
        &mut self,
        source: &'a UiBlueprint,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        nodes: &'a [Node],
        depth: usize,
    ) -> Checked<usize> {
        let lexical = scope.template_depth.is_some();
        let template_root = scope.template_depth == Some(depth);
        let aliases = scope.locals.len();
        if lexical {
            for node in nodes.iter().filter(|node| node.tag == "consume") {
                if let Some(entry) = node.prop("default") {
                    self.compile_entry(entry, scope)?;
                }
            }
        }
        let consumers = lexical
            && body.enter_consumers(self, source, nodes, &mut scope.locals, template_root)?;
        if consumers {
            for (index, node) in nodes
                .iter()
                .filter(|node| node.tag == "consume")
                .enumerate()
            {
                if let (Some(name), Some(ty)) = (node.text("as"), self.type_tables.get(node.span)) {
                    let (kind, nullable) = ty.storage();
                    scope.kinds.insert(name, kind.unwrap_or(ValueKind::Null));
                    scope.loops.retain(|(item, _)| *item != name);
                    if nullable {
                        scope.nullable.insert(name);
                    } else {
                        scope.nullable.remove(name);
                    }
                    if !node.flag("inout") {
                        scope.captures.push(aliases + index);
                    }
                }
            }
        }
        if lexical {
            for node in nodes.iter().filter(|node| node.tag == "provide") {
                if node.flag("writable") {
                    self.compile_entry(&writable_provider(node)?, scope)?;
                } else {
                    self.compile_entry(node.require_arg(1)?, scope)?;
                }
            }
        }
        let providers = lexical && body.enter_providers(self, source, nodes, &scope.locals)?;
        Ok(usize::from(consumers) + usize::from(providers))
    }

    fn compile_pattern_scope<'a>(&self, arm: &'a Node, scope: &mut CompileScope<'a>) -> Result<()> {
        let pattern = self
            .type_tables
            .pattern(arm.span)
            .ok_or_else(|| invalid(arm.span, "unlinked match arm"))?;
        for name in pattern_binders(arm) {
            let ty = pattern
                .bindings()
                .iter()
                .find_map(|binding| (binding.name == name).then_some(binding.ty));
            scope.capture(name, ty);
        }
        Ok(())
    }

    #[inline(never)]
    fn compile_node_entries<'a>(
        &mut self,
        source: &'a UiBlueprint,
        node: &'a Node,
        body: &mut ManifestBody,
        scope: &CompileScope<'a>,
        depth: usize,
    ) -> Checked<bool> {
        self.check_limit(SandboxLimit::Depth, depth, node.span)?;
        if node.tag == "@choreography" {
            let entry = node.prop("observe").expect("lowered observation");
            self.compile_entry(entry, scope)?;
            body.entry(self, source, entry, &scope.locals, None)?;
            body.choreography_assets(source, node)?;
            return Ok(false);
        }
        if node.tag == "tokens" && scope.template_depth.is_some() {
            for token in &node.children {
                inline_token(source, token)?;
                let entry = token.require_arg(0)?;
                self.compile_entry(entry, scope)?;
                body.entry(self, source, entry, &scope.locals, None)?;
            }
            return Ok(false);
        }
        if node.tag == "on" && scope.template_depth.is_some() {
            let limits = self
                .sandbox
                .as_ref()
                .map_or_else(SandboxLimits::default, |sandbox| sandbox.policy.limits);
            let mut pending: Vec<_> = node.children.iter().collect();
            let mut operation_count = 0;
            while let Some(operation) = pending.pop() {
                operation_count += 1;
                pending.extend(&operation.children);
            }
            limits.check(SandboxLimit::EventOps, operation_count, node.span)?;
            node.span.ensure(
                node.args().count() == 1
                    && !node.name()?.is_empty()
                    && node.entries.iter().all(|entry| {
                        entry.name.is_none()
                            || matches!(entry.field(), "@event-binder" | "@pack-event")
                            || entry.field().starts_with("@bind:")
                    }),
                "expected an event name and optional payload bindings",
            )?;
            let mut handler = scope.clone();
            for (field, binder) in event_binders(node) {
                let ty = self.type_tables.get(node.span).and_then(|ty| match field {
                    Some(field) => ty.field(field),
                    None => Some(ty),
                });
                let ty = ty.and_then(|ty| {
                    let (kind, nullable) = ty.storage();
                    Some(ExprType::new(kind?, nullable))
                });
                handler.capture(binder, ty);
            }
            self.compile_operations(
                source,
                body,
                &mut handler,
                &node.children,
                &mut FxHashSet::default(),
            )?;
            return Ok(false);
        }
        let parameter = if scope.template_depth == Some(depth) {
            body.parameter_node(node)
        } else {
            None
        };
        self.anchors |= scope.template_depth.is_some() && node.prop("anchor").is_some();
        for entry in &*node.entries {
            let rich_consumer = node.tag == "rich_text" && entry.field() == "value"
                || matches!(
                    node.tag.as_str(),
                    "let" | "computed" | "param" | "out" | "state" | "use"
                );
            self.compile_entry_for(entry, scope, rich_consumer)?;
        }
        body.node_entries(
            self,
            source,
            node,
            &scope.locals,
            parameter,
            scope.template_depth.is_some(),
        )?;
        Ok(true)
    }

    fn program_callee(&self, node: &Node, validate: bool) -> Checked<SmolStr> {
        let callee = self.template_name(node.span.file_id, node.name()?);
        node.span.ensure(
            !validate || self.templates.contains_key(&callee),
            "unknown or private template",
        )?;
        Ok(callee)
    }

    #[inline(never)]
    fn slot_exports<'a>(
        &self,
        source: &'a UiBlueprint,
        callee: &str,
    ) -> Checked<FxHashMap<&'a str, SmallVec<[&'a str; 4]>>> {
        let mut exports = FxHashMap::<_, SmallVec<_>>::default();
        if let Some(Template::Source(index) | Template::Compiled(index)) =
            self.templates.get(callee)
        {
            let mut pending: SmallVec<[_; 8]> =
                source.declarations[*index].children.iter().collect();
            while let Some(part) = pending.pop() {
                if part.tag == "slot" {
                    exports
                        .entry(part.name()?)
                        .or_default()
                        .extend(slot_arguments(part).filter_map(use_argument));
                } else if part.tag == "use" {
                    for child in &part.children {
                        if child.slot_input() {
                            pending.extend(&child.children);
                        } else {
                            pending.push(child);
                        }
                    }
                    continue;
                } else if part.tag == "tokens" {
                    continue;
                }
                pending.extend(&part.children);
            }
        }
        Ok(exports)
    }

    #[inline(never)]
    fn enter_compile_node<'a>(
        &mut self,
        source: &'a UiBlueprint,
        node: &'a Node,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
    ) -> Checked<bool> {
        if scope.template_depth.is_some() && scope.validate {
            self.validate_element(node)?;
        }
        let slot = node.tag == "slot" && body.slot_actions(self, source, node, &scope.locals)?;
        if slot {
            scope
                .locals
                .extend(slot_arguments(node).filter_map(use_argument));
        }
        if matches!(node.tag.as_str(), "for" | "virtual-for") {
            let item = if node.tag == "for" {
                node.loop_inputs()?.1
            } else {
                node.prop("item")
                    .and_then(Entry::as_str)
                    .ok_or_else(|| invalid(node.span, "missing virtual row name"))?
            };
            if item != "_" {
                scope.loops.push((item, node));
                scope.locals.push(item);
            }
            if let Some(index) = loop_index(node) {
                scope.locals.push(index);
            }
        }
        validate_flow_keys(&node.children)?;
        Ok(slot)
    }

    pub(super) fn compile_template(&mut self, name: &str, span: Span, depth: usize) -> Checked<()> {
        enum Step {
            Enter(SmolStr, Span, usize),
            Compile(SmolStr, usize, usize),
        }
        let source = self.source.clone();
        let mut pending = SmallVec::<[_; 8]>::new();
        pending.push(Step::Enter(name.into(), span, depth));
        while let Some(step) = pending.pop() {
            match step {
                Step::Enter(name, span, depth) => {
                    let template = self
                        .templates
                        .get_mut(&name)
                        .ok_or_else(|| invalid(span, format!("unknown template `{name}`")))?;
                    let index = match template {
                        Template::Compiled(_) => continue,
                        Template::Checking => {
                            return Err(
                                invalid(span, format!("template cycle through `{name}`")).into()
                            );
                        }
                        Template::Source(index) => *index,
                    };
                    *template = Template::Checking;
                    let children = &source.declarations[index].children;
                    let mut nodes = SmallVec::<[_; 8]>::new();
                    nodes.extend(children.iter().rev().map(|node| (node, depth)));
                    pending.push(Step::Compile(name, index, depth));
                    let first_call = pending.len();
                    while let Some((node, depth)) = nodes.pop() {
                        if node.tag == "use" {
                            let callee = self.program_callee(node, true)?;
                            pending.push(Step::Enter(callee, node.require_arg(0)?.span, depth + 1));
                        }
                        if !matches!(node.tag.as_str(), "on" | "tokens" | "@choreography") {
                            nodes
                                .extend(node.children.iter().rev().map(|child| (child, depth + 1)));
                        }
                    }
                    pending[first_call..].reverse();
                }
                Step::Compile(name, index, depth) => {
                    self.compile_body(
                        &source,
                        &source.declarations[index].children,
                        index,
                        depth,
                        true,
                    )?;
                    self.templates.insert(name, Template::Compiled(index));
                }
            }
        }
        Ok(())
    }
}
