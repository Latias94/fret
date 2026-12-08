use std::ops::Range;

use super::{
    CompiledModule, Element, Entry, IncomingCalls, ManifestBody, ManifestEntry, ManifestScope,
    Node, Parsed, PathId, PathSite, PropExpr, Property, SiteEntry, Span, UiBlueprint, ValueSite,
    site, token_path, use_argument,
};
use crate::blueprint::{BlueprintManifest, SpanCheck, parameter_name, path_head};
use crate::expr::{ActionResult, VectorChannel};
use crate::lowering::types::{ContextId, context_id};
use crate::patch::expand::{argument_winners, property_winners, writable_provider};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;

#[derive(Debug)]
pub(super) struct Value {
    span: Span,
    sources: SmallVec<[Source; 1]>,
}

#[derive(Debug)]
enum Source {
    Name(SmolStr),
    Lookup(PathId, LexicalScope),
}

#[derive(Debug, Default)]
pub(super) struct Scopes {
    slots: Vec<Slot>,
    frames: Vec<Frame>,
    active: Option<usize>,
    named_content: bool,
    inputs: Option<usize>,
    exports: Option<usize>,
}

#[derive(Debug)]
struct Slot {
    name: SmolStr,
    exports: SmallVec<[(SmolStr, ValueSite); 2]>,
    outlet: Option<usize>,
}

#[derive(Debug)]
struct Frame {
    outer: Option<usize>,
    locals: Range<usize>,
    binding: SlotBinding,
}

#[derive(Debug)]
enum SlotBinding {
    Projection { call: usize, name: SmolStr },
    Fallback(usize),
    Consumers(Box<[Consumer]>),
    Providers(Box<[Provider]>),
}

#[derive(Debug)]
struct Consumer {
    alias: SmolStr,
    name: SmolStr,
    context: Option<ContextId>,
    required_write: bool,
    fallback: Option<ValueSite>,
    span: Span,
}

#[derive(Debug)]
struct Provider {
    name: SmolStr,
    context: Option<ContextId>,
    value: ValueSite,
    writable: bool,
}

impl Frame {
    fn provider(&self, consumer: &Consumer) -> Option<&Provider> {
        let SlotBinding::Providers(providers) = &self.binding else {
            return None;
        };
        providers.iter().rfind(|provider| match consumer.context {
            Some(id) => provider.context == Some(id),
            None => provider.context.is_none() && provider.name == consumer.name,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct LexicalScope {
    frame: Option<usize>,
    after: usize,
}

impl Scopes {
    pub(super) fn active_frame(&self) -> Option<usize> {
        self.active
    }

    fn export(&self, consumer: &Consumer) -> Option<&Provider> {
        self.frames[self.exports?].provider(consumer)
    }

    fn outlet_providers<'a>(
        &'a self,
        slot: &'a str,
        consumer: &'a Consumer,
    ) -> impl Iterator<Item = Option<&'a Provider>> {
        self.slots
            .iter()
            .filter(move |outlet| outlet.name == slot)
            .map(|outlet| {
                self.scopes(outlet.outlet)
                    .find_map(|frame| frame.provider(consumer))
            })
    }

    fn enter(&mut self, binding: SlotBinding, locals: Range<usize>) {
        let index = self.frames.len();
        self.frames.push(Frame {
            outer: self.active,
            locals,
            binding,
        });
        self.active = Some(index);
    }

    fn scopes(&self, active: Option<usize>) -> impl Iterator<Item = &Frame> {
        std::iter::successors(active, |&index| self.frames[index].outer)
            .map(|index| &self.frames[index])
    }

    pub(super) fn capture(&self, path: &str, locals: &[&str]) -> LexicalScope {
        let name = if locals.contains(&path) {
            path
        } else {
            path_head(path)
        };
        // Lexical bindings hide outer declarations. Slot exports resolve in the outlet.
        let after = locals
            .iter()
            .enumerate()
            .rfind(|(index, local)| {
                **local == name
                    && !self
                        .scopes(self.active)
                        .any(|frame| frame.locals.contains(index))
            })
            .map_or(0, |(index, _)| index + 1);
        LexicalScope {
            frame: self.active,
            after,
        }
    }
}

impl ManifestBody {
    pub(in crate::patch) fn enter_consumers<'a>(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        nodes: &'a [Node],
        locals: &mut SmallVec<[&'a str; 4]>,
        template_root: bool,
    ) -> Parsed<bool> {
        let start = locals.len();
        let mut consumers = Vec::new();
        for node in nodes.iter().filter(|node| node.tag == "consume") {
            let name = node.name()?;
            let alias = node.text("as").unwrap_or(name);
            let context = context_id(node);
            consumers.push(Consumer {
                alias: alias.into(),
                name: name.into(),
                context,
                required_write: context.is_some() && node.flag("inout-required"),
                fallback: context
                    .and(node.prop("default"))
                    .map(|entry| self.value(program, source, entry, &locals[..start], true))
                    .transpose()?,
                span: node.span,
            });
            locals.push(alias);
        }
        if consumers.is_empty() {
            return Ok(false);
        }
        self.action_scopes.enter(
            SlotBinding::Consumers(consumers.into()),
            start..locals.len(),
        );
        if template_root {
            self.action_scopes.inputs = self.action_scopes.active;
        }
        Ok(true)
    }

    pub(in crate::patch) fn enter_providers(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        nodes: &[Node],
        locals: &[&str],
        exported: bool,
    ) -> Parsed<bool> {
        let mut providers = Vec::new();
        for node in nodes.iter().filter(|node| node.tag == "provide") {
            let writable = node.flag("writable");
            let value = if writable {
                self.value(program, source, &writable_provider(node)?, locals, true)?
            } else {
                self.value(program, source, node.require_arg(1)?, locals, true)?
            };
            providers.push(Provider {
                name: node.name()?.into(),
                context: context_id(node),
                value,
                writable,
            });
        }
        if providers.is_empty() {
            return Ok(false);
        }
        let frame = self.action_scopes.frames.len();
        self.sites
            .extend((0..providers.len()).map(|index| SiteEntry::Provider(frame, index)));
        self.action_scopes.enter(
            SlotBinding::Providers(providers.into()),
            locals.len()..locals.len(),
        );
        if exported {
            self.action_scopes.exports = Some(frame);
        }
        Ok(true)
    }

    pub(super) fn action_value(
        &self,
        program: &CompiledModule,
        source: &UiBlueprint,
        entry: &Entry,
        locals: &[&str],
    ) -> Parsed<Option<Value>> {
        let sources = if let PropExpr::Asset(reference) = &entry.value {
            let uri = source.asset_uri(entry.span, reference)?;
            smallvec![Source::Name(uri.as_str().into())]
        } else if let Some(name) = entry.as_str() {
            smallvec![Source::Name(name.into())]
        } else {
            program
                .expression(entry)
                .into_iter()
                .flat_map(|expr| expr.action_results())
                .filter_map(|result| {
                    let path = match result {
                        ActionResult::Name(name) => return Some(Source::Name(name.into())),
                        ActionResult::Path(path) => path,
                    };
                    let name = program.symbol(path);
                    if name != path_head(name) && !locals.contains(&name)
                        || token_path(name)
                        || name.starts_with("@slot:")
                        || self.action_scopes.active.is_none() && !self.receives(name)
                    {
                        return None;
                    }
                    Some(Source::Lookup(
                        path,
                        self.action_scopes.capture(name, locals),
                    ))
                })
                .collect()
        };
        Ok((!sources.is_empty()).then_some(Value {
            span: entry.span,
            sources,
        }))
    }

    pub(in crate::patch) fn action_entry(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        entry: &Entry,
        locals: &[&str],
    ) -> Parsed<()> {
        if let Some(value) = self.action_value(program, source, entry, locals)? {
            self.sites.push(SiteEntry::ActionResult(value));
        }
        Ok(())
    }

    pub(in crate::patch) fn project_actions(
        &mut self,
        call: usize,
        name: &str,
        locals: Range<usize>,
        named_content: bool,
    ) {
        self.action_scopes.named_content = named_content;
        self.action_scopes.enter(
            SlotBinding::Projection {
                call,
                name: name.into(),
            },
            locals,
        );
    }

    pub(in crate::patch) fn slot_actions(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        node: &Node,
        locals: &[&str],
    ) -> Parsed<bool> {
        let scopes = &mut self.action_scopes;
        if std::mem::take(&mut scopes.named_content) {
            return Ok(false);
        }
        let mut exports = SmallVec::new();
        for entry in crate::patch::expand::slot_arguments(node) {
            if let Some(name) = use_argument(entry) {
                exports.push((
                    name.into(),
                    self.value(program, source, entry, locals, true)?,
                ));
            }
        }
        let scopes = &mut self.action_scopes;
        let index = scopes.slots.len();
        let range = locals.len()..locals.len() + exports.len();
        scopes.slots.push(Slot {
            name: node.name()?.into(),
            exports,
            outlet: scopes.active,
        });
        scopes.enter(SlotBinding::Fallback(index), range);
        Ok(true)
    }

    pub(in crate::patch) fn leave_action_scope(&mut self) {
        let scopes = &mut self.action_scopes;
        scopes.active = scopes.active.and_then(|index| scopes.frames[index].outer);
    }
}

impl super::ManifestGraph {
    pub(in crate::patch) fn check_contexts(&self, main: Option<usize>) -> Parsed<()> {
        let incoming = self.incoming(0..self.bodies.len(), None);
        let mut requirements = FxHashMap::default();
        for (index, body) in self.bodies.iter().enumerate() {
            if body.template.is_none() || Some(index) != main && incoming.contains_key(&index) {
                continue;
            }
            let scopes = &body.action_scopes;
            let inputs = scopes
                .inputs
                .and_then(|frame| match &scopes.frames[frame].binding {
                    SlotBinding::Consumers(consumers) => Some(consumers.as_ref()),
                    _ => None,
                })
                .unwrap_or_default();
            if let Some(consumer) = self
                .requirements(index, &mut requirements)?
                .into_iter()
                .find(|consumer| {
                    Some(index) == main
                        || !inputs.iter().any(|input| std::ptr::eq(input, *consumer))
                })
            {
                return self.missing(consumer);
            }
        }
        Ok(())
    }

    pub(super) fn check_entry_context(&self, index: usize) -> Parsed<()> {
        self.requirements(index, &mut FxHashMap::default())?
            .first()
            .map_or(Ok(()), |consumer| self.missing(consumer))
    }

    fn missing(&self, consumer: &Consumer) -> Parsed<()> {
        crate::blueprint::fail(
            consumer.span,
            if consumer.required_write {
                format!("no writable lexical provider for `{}`", consumer.name)
            } else {
                format!("no lexical provider for `{}`", consumer.name)
            },
        )
    }

    fn requirements<'a>(
        &'a self,
        index: usize,
        cache: &mut FxHashMap<usize, Vec<&'a Consumer>>,
    ) -> Parsed<Vec<&'a Consumer>> {
        if let Some(requirements) = cache.get(&index) {
            return Ok(requirements.clone());
        }
        let body = &self.bodies[index];
        let scopes = &body.action_scopes;
        let has_provider = |start, consumer: &Consumer| -> Parsed<bool> {
            let check = |provider: &Provider| {
                consumer.span.ensure(
                    !consumer.required_write || provider.writable,
                    "no writable lexical provider: nearest context provider is read-only",
                )
            };
            for frame in scopes.scopes(start) {
                if let Some(provider) = frame.provider(consumer) {
                    check(provider)?;
                    return Ok(true);
                }
                if let SlotBinding::Projection { call, name } = &frame.binding
                    && let Some(callee) = body.calls[*call].callee
                {
                    let callee_scopes = &self.bodies[callee].action_scopes;
                    if consumer.context.is_none() {
                        if let Some(provider) = callee_scopes.export(consumer) {
                            check(provider)?;
                            return Ok(true);
                        }
                    } else {
                        let mut found = false;
                        let mut unprovided = false;
                        for provider in callee_scopes.outlet_providers(name, consumer) {
                            if let Some(provider) = provider {
                                check(provider)?;
                                found = true;
                            } else {
                                unprovided = true;
                            }
                        }
                        if found && !unprovided {
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        };
        let mut missing = Vec::new();
        for frame in &scopes.frames {
            if let SlotBinding::Consumers(consumers) = &frame.binding {
                for consumer in consumers
                    .iter()
                    .filter(|consumer| consumer.required_write || consumer.context.is_none())
                {
                    if !has_provider(frame.outer, consumer)? {
                        missing.push(consumer);
                    }
                }
            }
        }
        for call in &body.calls {
            if let Some(callee) = call.callee {
                for consumer in self.requirements(callee, cache)? {
                    if !has_provider(call.scope, consumer)?
                        && !missing.iter().any(|prior| std::ptr::eq(*prior, consumer))
                    {
                        missing.push(consumer);
                    }
                }
            }
        }
        cache.insert(index, missing.clone());
        Ok(missing)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Context {
    body: usize,
    arguments: Arguments,
    before: Option<usize>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Arguments {
    Incoming,
    Defaults,
    Call(usize),
}

#[derive(Clone, Copy)]
struct ScopedProperty<'a> {
    scope: Context,
    property: &'a Property,
    binding: bool,
}

type ArgumentsAtCall<'a> = SmallVec<[ScopedProperty<'a>; 4]>;
type Aliases<'a> = SmallVec<[(Context, &'a ValueSite, Option<VectorChannel>); 2]>;

#[derive(Clone, Copy)]
enum Origin {
    Free,
    Instance(Span),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Set,
    Binding,
}

pub(super) struct Trace<'a, 'graph> {
    program: &'a CompiledModule,
    incoming: &'graph IncomingCalls,
    scope: ManifestScope,
    invocations: Vec<(Context, usize)>,
    contexts: FxHashMap<(Context, usize), usize>,
    resolving_rest: FxHashSet<usize>,
    seen_actions: FxHashSet<(Context, *const Value)>,
    emitted_actions: FxHashSet<(&'a str, Span)>,
    emitted_assets: FxHashSet<*const ManifestEntry>,
    emitted_reads: FxHashSet<(*const PathSite, Option<VectorChannel>, bool)>,
    emitted_writes: FxHashSet<(*const PathSite, Option<VectorChannel>, bool)>,
}

impl<'a, 'graph> Trace<'a, 'graph> {
    pub(super) fn new(
        program: &'a CompiledModule,
        incoming: &'graph IncomingCalls,
        scope: ManifestScope,
    ) -> Self {
        Self {
            program,
            incoming,
            scope,
            invocations: Vec::new(),
            contexts: FxHashMap::default(),
            resolving_rest: FxHashSet::default(),
            seen_actions: FxHashSet::default(),
            emitted_actions: FxHashSet::default(),
            emitted_assets: FxHashSet::default(),
            emitted_reads: FxHashSet::default(),
            emitted_writes: FxHashSet::default(),
        }
    }

    fn context(&self, body: usize) -> Context {
        Context {
            body,
            arguments: if self.incoming.contains_key(&body) {
                Arguments::Incoming
            } else {
                Arguments::Defaults
            },
            before: None,
        }
    }

    pub(super) fn describe(
        &mut self,
        body: usize,
        site: &'a SiteEntry,
        out: &mut BlueprintManifest,
    ) {
        let context = self.context(body);
        match site {
            SiteEntry::Value(value) => self.describe_value(context, value, false, out),
            SiteEntry::Provider(frame, index) => {
                let scopes = &self.program.manifest.bodies[body].action_scopes;
                if let SlotBinding::Providers(providers) = &scopes.frames[*frame].binding {
                    self.describe_value(context, &providers[*index].value, false, out);
                }
            }
            SiteEntry::Default(index) => self.describe_default(context, *index, out),
            SiteEntry::Element(element) => self.describe_element(context, element, out),
            SiteEntry::Call(call) => self.describe_arguments(context, *call, out),
            SiteEntry::SetTarget(path) => self.describe_access(context, path, Access::Set, out),
            SiteEntry::Write(entry) => out.write_paths.push(entry.clone()),
            SiteEntry::Extern(entry) | SiteEntry::InputSeat(entry) => {
                out.read_paths.push(entry.clone())
            }
            SiteEntry::Action(entry) => out.actions.push(entry.clone()),
            SiteEntry::ActionResult(value) => {
                self.describe_actions(context, value, &mut out.actions)
            }
            SiteEntry::Asset(entry) => out.assets.push(entry.clone()),
        }
    }

    fn describe_default(&mut self, context: Context, index: usize, out: &mut BlueprintManifest) {
        let parameter = &self.program.manifest.bodies[context.body].parameters[index];
        let Some(value) = &parameter.default else {
            return;
        };
        let mut contexts = self.concrete(context);
        if matches!((self.scope, context.arguments), (ManifestScope::SourceDocument(root), Arguments::Incoming) if root != Some(context.body))
        {
            contexts.push(Context {
                arguments: Arguments::Defaults,
                ..context
            });
        }
        for context in contexts {
            if self.argument(context, &parameter.name).is_none() {
                self.describe_value(
                    Context {
                        before: Some(index),
                        ..context
                    },
                    value,
                    false,
                    out,
                );
            }
        }
    }

    fn describe_arguments(&mut self, caller: Context, index: usize, out: &mut BlueprintManifest) {
        let bodies = &self.program.manifest.bodies;
        let call = &bodies[caller.body].calls[index];
        let Some(callee) = call.callee else {
            for property in argument_winners(&call.arguments, |property| property.entry.field()) {
                self.describe_value(caller, &property.value, false, out);
            }
            return;
        };
        for context in self.invoke_all(caller, index) {
            for ScopedProperty {
                scope, property, ..
            } in self.arguments(context)
            {
                if bodies[callee].receives(property.entry.field()) {
                    self.describe_value(scope, &property.value, false, out);
                }
            }
        }
    }

    fn describe_element(
        &mut self,
        context: Context,
        element: &'a Element,
        out: &mut BlueprintManifest,
    ) {
        let contexts = if element.rest
            || element
                .properties
                .iter()
                .any(|property| property.value.forward.is_some())
        {
            self.concrete(context)
        } else {
            smallvec![context]
        };
        let body = &self.program.manifest.bodies[context.body];
        for context in contexts {
            let arguments = if element.rest {
                self.arguments(context)
            } else {
                SmallVec::new()
            };
            let inline = element.properties.iter().map(|property| ScopedProperty {
                scope: context,
                property,
                binding: false,
            });
            let rest = arguments
                .iter()
                .copied()
                .filter(|argument| !body.receives(argument.property.entry.field()));
            let declarations = inline.chain(rest).filter_map(|argument| {
                let forwarded = self.forwarded(argument.scope, &argument.property.value);
                if forwarded.is_some_and(|(present, _)| !present) {
                    return None;
                }
                Some((
                    argument.property.entry.field(),
                    &argument.property.entry,
                    (
                        argument,
                        forwarded.is_some_and(|(_, route)| route.is_some()),
                    ),
                ))
            });
            for (name, binding, entry, (declaration, forwarded)) in
                property_winners(&element.tag, declarations)
            {
                let binding = binding
                    || declaration.binding
                    || forwarded
                    || declaration.scope == context
                        && self.passes_binding(body, &arguments, name, entry);
                self.describe_value(declaration.scope, &declaration.property.value, binding, out);
            }
        }
    }

    fn describe_value(
        &mut self,
        context: Context,
        value: &'a ValueSite,
        binding: bool,
        out: &mut BlueprintManifest,
    ) {
        if let Some(asset) = &value.asset
            && self.emitted_assets.insert(std::ptr::from_ref(asset))
        {
            out.assets.push(asset.clone());
        }
        if binding && let Some(path) = self.write_path(context, value) {
            self.describe_access(context, path, Access::Binding, out);
        }
        if !binding || value.direct().is_none() {
            for path in &value.paths {
                self.describe_access(context, path, Access::Read, out);
            }
        }
    }

    fn describe_access(
        &mut self,
        context: Context,
        source: &'a PathSite,
        access: Access,
        out: &mut BlueprintManifest,
    ) {
        let mut pending: SmallVec<[_; 4]> = smallvec![(context, source, None)];
        let mut seen = FxHashSet::default();
        while let Some((context, path, projected)) = pending.pop() {
            if projected.is_some() && path.entry.channel.is_some() {
                continue;
            }
            let channel = projected.or(path.entry.channel);
            let name = self.program.symbol(path.symbol);
            let (origin, aliases) = self.resolve(context, name, path.scope, access, false);
            if let Some(origin) = origin {
                let local = match origin {
                    Origin::Instance(span) => Some(span),
                    Origin::Free => None,
                };
                // Arguments and slot exports record their own reads. Keep the additional
                // channel here when the consumer projects a component of an aliased vector.
                if access != Access::Set && (std::ptr::eq(source, path) || projected.is_some()) {
                    self.record_read(path, channel, local, out);
                }
                if access != Access::Read
                    && self.emitted_writes.insert((
                        std::ptr::from_ref(path),
                        channel,
                        local.is_some(),
                    ))
                {
                    out.write_paths.push(self.path_entry(path, channel, local));
                }
            }
            if seen.insert((context, std::ptr::from_ref(path), channel)) {
                pending.extend(aliases.into_iter().filter_map(|(scope, value, component)| {
                    let channel = component.or(channel);
                    let path = if access == Access::Read {
                        channel?;
                        value.direct()?
                    } else {
                        self.write_path(scope, value)?
                    };
                    Some((scope, path, channel))
                }));
            }
        }
    }

    fn record_read(
        &mut self,
        path: &'a PathSite,
        channel: Option<VectorChannel>,
        local: Option<Span>,
        out: &mut BlueprintManifest,
    ) {
        if self
            .emitted_reads
            .insert((std::ptr::from_ref(path), channel, local.is_some()))
        {
            out.read_paths.push(self.path_entry(path, channel, local));
        }
    }

    fn path_entry(
        &self,
        path: &PathSite,
        channel: Option<VectorChannel>,
        local: Option<Span>,
    ) -> ManifestEntry {
        let mut entry = path.entry.clone();
        entry.channel = channel;
        entry.instance_local = local.is_some();
        entry.local_declaration = local;
        if local.is_some() {
            entry.name = self.program.symbol(path.symbol).into();
        }
        entry
    }

    fn describe_actions(
        &mut self,
        context: Context,
        value: &'a Value,
        out: &mut Vec<ManifestEntry>,
    ) {
        let mut pending: SmallVec<[_; 4]> = smallvec![(context, value)];
        while let Some((context, value)) = pending.pop() {
            if !self
                .seen_actions
                .insert((context, std::ptr::from_ref(value)))
            {
                continue;
            }
            for source in &value.sources {
                match source {
                    Source::Name(name) => {
                        if !name.is_empty()
                            && self.emitted_actions.insert((name.as_str(), value.span))
                        {
                            out.push(site(name, value.span));
                        }
                    }
                    Source::Lookup(path, scope) => {
                        let name = self.program.symbol(*path);
                        let (_, aliases) = self.resolve(context, name, *scope, Access::Read, true);
                        pending.extend(
                            aliases.into_iter().filter_map(|(scope, value, _)| {
                                Some((scope, value.action.as_ref()?))
                            }),
                        );
                    }
                }
            }
        }
    }

    fn passes_binding(
        &self,
        body: &ManifestBody,
        arguments: &[ScopedProperty<'a>],
        name: &str,
        entry: &Entry,
    ) -> bool {
        arguments.iter().any(|argument| {
            argument.binding && parameter_name(argument.property.entry.field()) == name
        }) && body.parameter(name).is_some()
            && self.program.is_parameter_reference(entry, name)
    }

    fn arguments(&self, context: Context) -> ArgumentsAtCall<'a> {
        let Arguments::Call(index) = context.arguments else {
            return SmallVec::new();
        };
        let (caller, index) = self.invocations[index];
        let body = &self.program.manifest.bodies[caller.body];
        let call = &body.calls[index];
        let inherited = if call.rest {
            self.arguments(caller)
        } else {
            SmallVec::new()
        };
        let mut arguments = call
            .arguments
            .iter()
            .filter_map(|property| {
                let field = property.entry.field();
                let forwarded = self.forwarded(caller, &property.value);
                if forwarded.is_some_and(|(present, _)| !present) {
                    return None;
                }
                Some(ScopedProperty {
                    scope: caller,
                    property,
                    binding: field.starts_with("bind:")
                        || forwarded.is_some_and(|(_, route)| route.is_some())
                        || self.passes_binding(
                            body,
                            &inherited,
                            parameter_name(field),
                            &property.entry,
                        ),
                })
            })
            .collect::<ArgumentsAtCall<'a>>();
        if !inherited.is_empty() {
            let class = inherited
                .iter()
                .rfind(|argument| argument.property.entry.field() == "class")
                .copied();
            if body.forwards_rest {
                arguments.extend(
                    inherited
                        .into_iter()
                        .filter(|argument| !body.receives(argument.property.entry.field())),
                );
            }
            arguments.extend(class);
        }
        argument_winners(arguments, |argument| argument.property.entry.field())
    }

    fn argument(&self, context: Context, name: &str) -> Option<ScopedProperty<'a>> {
        self.arguments(context)
            .into_iter()
            .rfind(|argument| parameter_name(argument.property.entry.field()) == name)
    }

    fn forwarded(
        &self,
        context: Context,
        value: &'a ValueSite,
    ) -> Option<(bool, Option<&'a PathSite>)> {
        let forward = value.forward.as_ref()?;
        let body = &self.program.manifest.bodies[context.body];
        for (index, access) in forward.iter().enumerate() {
            let terminal = index + 1 == forward.len();
            let Some(path) = access.and_then(|access| value.path(access)) else {
                break;
            };
            if path.scope.after != 0 {
                break;
            }
            let name = self.program.symbol(path.symbol);
            if body.parameter(name).is_some() {
                if let Some(argument) = self.argument(context, name) {
                    return Some((true, argument.binding.then_some(path)));
                }
                if terminal {
                    return Some((false, None));
                }
            } else {
                if terminal
                    && index != 0
                    && body.state.get(name).is_some_and(|&(_, writable)| writable)
                {
                    return Some((true, Some(path)));
                }
                break;
            }
        }
        Some((true, None))
    }

    fn write_path(&self, context: Context, value: &'a ValueSite) -> Option<&'a PathSite> {
        match self.forwarded(context, value) {
            Some((_, route)) => route,
            None => value.direct(),
        }
    }

    fn concrete(&mut self, context: Context) -> SmallVec<[Context; 2]> {
        if !matches!(context.arguments, Arguments::Incoming) {
            return smallvec![context];
        }
        if !self.resolving_rest.insert(context.body) {
            return SmallVec::new();
        }
        let mut contexts = SmallVec::new();
        if matches!(self.scope, ManifestScope::Document)
            || matches!(self.scope, ManifestScope::SourceDocument(Some(root)) if root == context.body)
        {
            contexts.push(Context {
                arguments: Arguments::Defaults,
                ..context
            });
        }
        for incoming in self.incoming.get(&context.body).into_iter().flatten() {
            contexts.extend(self.invoke_all(self.context(incoming.caller), incoming.index));
        }
        self.resolving_rest.remove(&context.body);
        contexts
    }

    fn invoke_all(&mut self, caller: Context, index: usize) -> SmallVec<[Context; 2]> {
        let body = &self.program.manifest.bodies[caller.body];
        let call = &body.calls[index];
        if (call.rest && body.forwards_rest)
            || call
                .arguments
                .iter()
                .any(|argument| argument.value.forward.is_some())
        {
            self.concrete(caller)
                .into_iter()
                .filter_map(|caller| self.invoke(caller, index))
                .collect()
        } else {
            self.invoke(caller, index).into_iter().collect()
        }
    }

    fn invoke(&mut self, caller: Context, call: usize) -> Option<Context> {
        let callee = self.program.manifest.bodies[caller.body].calls[call].callee?;
        if !self.contexts.contains_key(&(caller, call)) {
            // Whole-document extraction can visit cycles before template validation.
            let mut ancestor = caller;
            while let Arguments::Call(index) = ancestor.arguments {
                let (outer, invoking) = self.invocations[index];
                if outer.body == caller.body && invoking == call {
                    return None;
                }
                ancestor = outer;
            }
        }
        let index = *self.contexts.entry((caller, call)).or_insert_with(|| {
            let index = self.invocations.len();
            self.invocations.push((caller, call));
            index
        });
        Some(Context {
            body: callee,
            arguments: Arguments::Call(index),
            before: None,
        })
    }

    fn resolve(
        &mut self,
        context: Context,
        path: &str,
        scope: LexicalScope,
        access: Access,
        document_defaults: bool,
    ) -> (Option<Origin>, Aliases<'a>) {
        let mut aliases = Aliases::new();
        if token_path(path) {
            return (Some(Origin::Free), aliases);
        }
        let name = path_head(path);
        let bodies = &self.program.manifest.bodies;
        let body = &bodies[context.body];
        let scopes = &body.action_scopes;
        for frame in scopes
            .scopes(scope.frame)
            .take_while(|frame| frame.locals.start >= scope.after)
        {
            let shadowed = match &frame.binding {
                SlotBinding::Fallback(slot) => {
                    if path == name {
                        scopes.slots[*slot].resolve(context, name, &mut aliases)
                    } else {
                        scopes.slots[*slot].contains(name)
                    }
                }
                SlotBinding::Projection { call, name: slot } => {
                    let Some(export) = body.calls[*call].slot_export(slot, name) else {
                        continue;
                    };
                    let mut matched = false;
                    let mut all_export = true;
                    for projector in self.invoke_all(context, *call) {
                        for outlet in bodies[projector.body]
                            .action_scopes
                            .slots
                            .iter()
                            .filter(|outlet| outlet.name == *slot)
                        {
                            matched = true;
                            all_export &= if path == name {
                                outlet.resolve(projector, export, &mut aliases)
                            } else {
                                outlet.contains(export)
                            };
                        }
                    }
                    matched && all_export
                }
                SlotBinding::Consumers(consumers) => {
                    if let Some((consumer, suffix)) = consumers
                        .iter()
                        .filter_map(|consumer| {
                            let suffix = path.strip_prefix(consumer.alias.as_str())?;
                            (suffix.is_empty() || suffix.starts_with('.'))
                                .then_some((consumer, suffix))
                        })
                        .min_by_key(|(_, suffix)| suffix.len())
                    {
                        let channel = suffix.strip_prefix('.').and_then(VectorChannel::from_name);
                        self.context_aliases(
                            context,
                            frame.outer,
                            consumer,
                            (access, channel),
                            &mut aliases,
                        );
                        true
                    } else {
                        false
                    }
                }
                SlotBinding::Providers(_) => false,
            };
            if shadowed {
                return (None, aliases);
            }
        }
        if scope.after != 0 {
            return (None, aliases);
        }
        if context.before.is_none()
            && let Some(&(span, _)) = body.state.get(name)
        {
            return (Some(Origin::Instance(span)), aliases);
        }
        if !body.receives(name) {
            return (Some(Origin::Free), aliases);
        }
        let free = if matches!(context.arguments, Arguments::Incoming) {
            if document_defaults
                && matches!(self.scope, ManifestScope::SourceDocument(root) if root != Some(context.body))
            {
                self.parameter(
                    Context {
                        arguments: Arguments::Defaults,
                        ..context
                    },
                    name,
                    access,
                    &mut aliases,
                );
            }
            let mut free = false;
            for context in self.concrete(context) {
                free |= self.parameter(context, name, access, &mut aliases);
            }
            free
        } else {
            self.parameter(context, name, access, &mut aliases)
        };
        if path != name {
            aliases.clear();
        }
        (free.then_some(Origin::Free), aliases)
    }

    fn context_aliases(
        &mut self,
        context: Context,
        frame: Option<usize>,
        consumer: &'a Consumer,
        (access, channel): (Access, Option<VectorChannel>),
        aliases: &mut Aliases<'a>,
    ) {
        let origin = context;
        let mut pending: SmallVec<[_; 4]> = smallvec![(context, frame)];
        let mut seen = FxHashSet::default();
        let bodies = &self.program.manifest.bodies;
        while let Some((context, start)) = pending.pop() {
            if !seen.insert((context, start)) {
                continue;
            }
            let scopes = &bodies[context.body].action_scopes;
            let mut found = false;
            for frame in scopes.scopes(start) {
                if let Some(provider) = frame.provider(consumer) {
                    if access == Access::Read || provider.writable {
                        aliases.push((context, &provider.value, channel));
                    }
                    found = true;
                    break;
                }
                if let SlotBinding::Projection { call, name } = &frame.binding
                    && let Some(callee) = bodies[context.body].calls[*call].callee
                {
                    let scopes = &bodies[callee].action_scopes;
                    let providers = if consumer.context.is_some() {
                        scopes
                            .outlet_providers(name, consumer)
                            .collect::<SmallVec<[_; 2]>>()
                    } else {
                        smallvec![scopes.export(consumer)]
                    };
                    found = !providers.is_empty() && providers.iter().all(Option::is_some);
                    for provider in providers.into_iter().flatten() {
                        if access != Access::Read && !provider.writable {
                            continue;
                        }
                        for projector in self.invoke_all(context, *call) {
                            aliases.push((projector, &provider.value, channel));
                        }
                    }
                    if found {
                        break;
                    }
                }
            }
            if !found {
                match context.arguments {
                    Arguments::Call(index) => {
                        let (caller, call) = self.invocations[index];
                        pending.push((caller, bodies[caller.body].calls[call].scope));
                    }
                    Arguments::Incoming => {
                        pending.extend(self.incoming.get(&context.body).into_iter().flatten().map(
                            |incoming| {
                                (
                                    self.context(incoming.caller),
                                    bodies[incoming.caller].calls[incoming.index].scope,
                                )
                            },
                        ))
                    }
                    Arguments::Defaults => {
                        if access == Access::Read
                            && let Some(fallback) = &consumer.fallback
                        {
                            aliases.push((origin, fallback, channel));
                        }
                    }
                }
            }
        }
    }

    // Reports whether this invocation leaves the name free in the declaring template.
    fn parameter(
        &self,
        context: Context,
        name: &str,
        access: Access,
        aliases: &mut Aliases<'a>,
    ) -> bool {
        let body = &self.program.manifest.bodies[context.body];
        if let Some(argument) = self.argument(context, name) {
            if access == Access::Read || argument.binding {
                aliases.push((argument.scope, &argument.property.value, None));
            }
            return false;
        }
        let Some(index) = body
            .parameter(name)
            .filter(|&index| context.before.is_none_or(|before| index < before))
        else {
            return true;
        };
        if (access == Access::Read)
            && let Some(value) = &body.parameters[index].default
        {
            aliases.push((
                Context {
                    before: Some(index),
                    ..context
                },
                value,
                None,
            ));
        }
        false
    }
}

impl Slot {
    fn contains(&self, name: &str) -> bool {
        self.exports.iter().any(|(key, _)| key == name)
    }

    fn resolve<'a>(&'a self, context: Context, name: &str, aliases: &mut Aliases<'a>) -> bool {
        let Some((_, value)) = self.exports.iter().rfind(|(key, _)| key == name) else {
            return false;
        };
        aliases.push((context, value, None));
        true
    }
}
