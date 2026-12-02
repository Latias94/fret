use fret_core::{NodeId, UiTree};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    CompiledModule, Desired, MountedNode, Template,
    expand::{call_properties, is_rest_marker},
    is_flow,
};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintError, BlueprintNode as Node, Parsed, PropExpr,
    SourceSpan as Span, UiBlueprint, fail, invalid, namespace_segment, parameter_name, path_head,
    use_argument,
};
use crate::expr::{CompiledExpr, EvalScratch, PathAccess};
use crate::schema::{
    BUILTIN_TAGS, PartPlacement, PartSpec, PropType, TagSpec, canonical_property, property_kind,
};
use crate::{UiValue, ValueKind};

#[derive(Clone, Copy)]
struct DeclaredType<'a> {
    name: &'a str,
    kind: ValueKind,
}

impl<'a> DeclaredType<'a> {
    fn read(node: &'a Node) -> Parsed<Option<Self>> {
        let Some(entry) = node.prop("type") else {
            return Ok(None);
        };
        let name = entry.require_text("expected a type name")?;
        let kind = match name {
            "any" => return Ok(None),
            "action" => ValueKind::Str,
            name => ValueKind::named(name)
                .ok_or_else(|| invalid(entry.span, format!("unknown type `{name}`")))?,
        };
        Ok(Some(Self { name, kind }))
    }
}

type Locals<'a> = SmallVec<[(&'a str, Option<DeclaredType<'a>>); 8]>;

fn add_loop_locals<'a>(locals: &mut Locals<'a>, item: &'a str) {
    locals.push((item, None));
    locals.push((
        "index",
        Some(DeclaredType {
            name: "int",
            kind: ValueKind::I64,
        }),
    ));
}

fn merge_slot_types<'a>(previous: &mut Locals<'a>, next: &Locals<'a>) {
    for (name, kind) in previous.iter_mut() {
        let next_kind = next
            .iter()
            .find(|(other, _)| other == name)
            .and_then(|(_, kind)| *kind);
        if kind.map(|value| value.kind) != next_kind.map(|value| value.kind) {
            *kind = None;
        }
    }
    for (name, _) in next {
        if !previous.iter().any(|(other, _)| other == name) {
            previous.push((name, None));
        }
    }
}

#[derive(Default)]
struct Signature<'a> {
    params: FxHashMap<&'a str, Option<DeclaredType<'a>>>,
    rest: SmallVec<[&'a Node; 2]>,
}

impl<'a> Signature<'a> {
    fn read(nodes: &'a [Node]) -> Parsed<Self> {
        let mut signature = Self::default();
        for node in nodes.iter().filter(|node| node.tag == "param") {
            signature
                .params
                .insert(node.name()?, DeclaredType::read(node)?);
        }
        let mut forwarding: SmallVec<[_; 8]> = nodes.iter().collect();
        while let Some(node) = forwarding.pop() {
            if matches!(node.tag.as_str(), "if" | "else-if" | "else") {
                forwarding.extend(&node.children);
            } else if (node.tag == "use" || !is_flow(&node.tag))
                && node.entries.iter().any(is_rest_marker)
            {
                signature.rest.push(node);
            }
        }
        Ok(signature)
    }
}

pub(super) fn validate_source(module: &CompiledModule, source: &UiBlueprint) -> Parsed<()> {
    SourceValidation::new(module, source, false)?.declarations()
}

pub(super) fn validate_properties(module: &CompiledModule) -> Vec<BlueprintError> {
    let mut validation = match SourceValidation::new(module, &module.source, true) {
        Ok(validation) => validation,
        Err(error) => return vec![error],
    };
    let mut errors: Vec<_> = validation.declarations().err().into_iter().collect();
    validation.style_properties(&mut errors);
    errors
}

struct SourceValidation<'a> {
    module: &'a CompiledModule,
    source: &'a UiBlueprint,
    check_properties: bool,
    signatures: FxHashMap<usize, Signature<'a>>,
    states: FxHashMap<SmolStr, Option<DeclaredType<'a>>>,
    empty_part_calls: FxHashSet<usize>,
    template_parts: FxHashMap<(usize, PartQuery, bool, bool), usize>,
}

impl<'a> SourceValidation<'a> {
    fn new(
        module: &'a CompiledModule,
        source: &'a UiBlueprint,
        check_properties: bool,
    ) -> Parsed<Self> {
        let mut validation = Self {
            module,
            source,
            check_properties,
            signatures: FxHashMap::default(),
            states: FxHashMap::default(),
            empty_part_calls: FxHashSet::default(),
            template_parts: FxHashMap::default(),
        };
        for (index, node) in source.declarations.iter().enumerate() {
            match node.tag.as_str() {
                "template" => {
                    validation
                        .signatures
                        .insert(index, Signature::read(&node.children)?);
                }
                "state" => {
                    validation
                        .states
                        .insert(source.qualified(node)?.into(), DeclaredType::read(node)?);
                }
                _ => {}
            }
        }
        Ok(validation)
    }

    fn declarations(&mut self) -> Parsed<()> {
        for node in &self.source.declarations {
            match node.tag.as_str() {
                "template" => self.template(node)?,
                "state" => self.default(node, &[])?,
                _ => {}
            }
        }
        Ok(())
    }

    fn template(&mut self, template: &'a Node) -> Parsed<()> {
        let mut locals = Locals::new();
        let mut names = FxHashSet::default();
        for node in template
            .children
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "param" | "state"))
        {
            let name = node.name()?;
            if !namespace_segment(name) || !names.insert(name) {
                return fail(
                    node.span,
                    format!("invalid or duplicate template declaration `{name}`"),
                );
            }
            locals.push((name, DeclaredType::read(node)?));
        }
        // Parameter defaults see the preceding parameters. All local state is in scope for the body.
        let mut defaults = Locals::new();
        for node in template.children.iter().filter(|node| node.tag == "param") {
            self.default(node, &defaults)?;
            defaults.push((node.name()?, DeclaredType::read(node)?));
        }
        for node in &template.children {
            match node.tag.as_str() {
                "param" => {}
                "state" => self.default(node, &locals)?,
                _ => self.visit(node, &mut locals)?,
            }
        }
        Ok(())
    }

    fn default(&self, node: &Node, locals: &[(&str, Option<DeclaredType<'a>>)]) -> Parsed<()> {
        if let Some(expected) = DeclaredType::read(node)?
            && let Some(entry) = node.arg(1).or_else(|| node.prop("default"))
        {
            let name = node.name()?;
            self.check_type(entry, locals, expected, node.tag == "param", || {
                format!("default of `{name}`")
            })?;
        }
        Ok(())
    }

    fn callee(&self, call: &Node) -> Parsed<usize> {
        let reference = call.name()?;
        let name = self.module.template_name(call.span.file_id, reference);
        match self.module.templates.get(name.as_str()) {
            Some(Template::Compiled(index) | Template::Source(index)) => Ok(*index),
            _ => fail(
                call.require_arg(0)?.span,
                format!("unknown or private template `{reference}`"),
            ),
        }
    }

    fn visit(&mut self, node: &'a Node, locals: &mut Locals<'a>) -> Parsed<()> {
        let count = locals.len();
        match node.tag.as_str() {
            "tokens" => return Ok(()),
            "use" => {
                let index = self.callee(node)?;
                for (_, entry, ()) in call_properties(node, (), &[], None) {
                    if let Some(name) = use_argument(entry) {
                        self.check_argument(index, name, entry, locals)?;
                    }
                }
                let scope = PartScope::default();
                if !self.check_properties {
                    self.validate_part_call(index, node, &scope)?;
                }
                let exports = self.call_slot_exports(index, node, locals, &scope)?;
                for child in &node.children {
                    let (slot, content) = if child.tag == "slot" {
                        (child.name()?, child.children.as_slice())
                    } else {
                        ("default", std::slice::from_ref(child))
                    };
                    if let Some(exports) = exports.get(slot) {
                        locals.extend(exports.iter().copied());
                    }
                    for child in content {
                        self.visit(child, locals)?;
                    }
                    locals.truncate(count);
                }
                return Ok(());
            }
            "slot" => locals.extend(self.slot_exports(node, locals)),
            "for" => {
                let (_, item, _) = node.loop_inputs()?;
                add_loop_locals(locals, item);
            }
            "set" => self.validate_write(node, locals)?,
            "param" | "state" => {
                return fail(node.span, "declaration must be a direct template child");
            }
            "on" | "emit" => {}
            _ if !is_flow(&node.tag) && (self.check_properties || node.tag == "render-slot") => {
                self.element_properties(node, locals)?
            }
            _ if !self.check_properties => {
                self.validate_static_parts(node, &PartScope::default())?
            }
            _ => {}
        }
        for child in &node.children {
            self.visit(child, locals)?;
        }
        locals.truncate(count);
        Ok(())
    }

    fn element_properties(&self, node: &Node, locals: &Locals<'a>) -> Parsed<()> {
        let tag = &node.tag;
        if tag == "render-slot" {
            if let Some(entry) = node.prop("bind:id") {
                return fail(entry.span, "use `id` for a render slot, not `bind:id`");
            }
            if node.prop("id").is_none() {
                return fail(node.span, "`render-slot` requires `id`");
            }
        }
        if !BUILTIN_TAGS
            .iter()
            .chain(self.module.custom_tags())
            .any(|spec| spec.tag == tag)
        {
            return fail(node.span, format!("unknown element `{tag}`"));
        }
        for entry in &*node.entries {
            if is_rest_marker(entry) {
                continue;
            }
            let name = canonical_property(tag, entry.field());
            if entry.name.is_none() && !super::is_text_tag(tag) && tag != "icon" {
                return fail(
                    entry.span,
                    format!("unexpected positional value for `{tag}`"),
                );
            }
            if crate::motion::Effect::inline(self.source, node, entry.field(), entry)?.is_some() {
                continue;
            }
            let Some(kind) = property_kind(tag, name, self.module.custom_tags()) else {
                if self.selector_argument(node, name) || entry.field() == "haptic" {
                    continue;
                }
                return fail(
                    entry.span,
                    format!("unknown property `{}` on `{tag}`", entry.field()),
                );
            };
            self.check_property(tag, name, kind, entry, locals)?;
        }
        Ok(())
    }

    fn check_property(
        &self,
        tag: &str,
        name: &str,
        kind: PropType,
        entry: &Entry,
        locals: &[(&str, Option<DeclaredType<'a>>)],
    ) -> Parsed<()> {
        let subject = || {
            if tag.is_empty() {
                format!("style property `{name}`")
            } else {
                format!("`{tag}` property `{name}`")
            }
        };
        if let Some(value) = constant(self.module, entry) {
            if (tag, name) == ("render-slot", "id") {
                return super::style::validate_render_slot_id(&value, entry.span);
            }
            if !valid_property_value(name, kind, &value) {
                return fail(
                    entry.span,
                    format!("invalid value for {} (expected {kind:?})", subject()),
                );
            }
        } else if let Some(actual) = self.entry_kind(entry, locals)
            && !valid_property_kind(name, kind, actual)
        {
            return fail(
                entry.span,
                format!(
                    "{} expects {kind:?}, got `{}`",
                    subject(),
                    kind_name(actual)
                ),
            );
        }
        Ok(())
    }

    fn style_properties(&self, errors: &mut Vec<BlueprintError>) {
        let module = self.module;
        let rules = module
            .base
            .sheet
            .rules
            .iter()
            .chain(module.rules(module.themes.keys().map(SmolStr::as_str)));
        for rule in rules {
            let tag = rule.selector.tag();
            for (node, effect) in &rule.properties {
                let name = canonical_property(tag, &node.tag);
                let subject = if (tag.as_str(), name) == ("render-slot", "id") {
                    tag.as_str()
                } else {
                    ""
                };
                if effect.is_none()
                    && let Some(kind) = property_kind(tag, name, module.custom_tags())
                    && let Some(entry) = node.arg(0)
                    && let Err(error) = self.check_property(subject, name, kind, entry, &[])
                {
                    errors.push(error);
                }
            }
        }
    }

    fn check_argument(
        &self,
        index: usize,
        name: &str,
        entry: &Entry,
        locals: &Locals<'a>,
    ) -> Parsed<()> {
        let mut accepted = name == "class";
        let parameter = parameter_name(name);
        let mut pending: SmallVec<[usize; 4]> = smallvec::smallvec![index];
        let mut seen = FxHashSet::default();
        while let Some(index) = pending.pop() {
            let signature = &self.signatures[&index];
            if !seen.insert(index) {
                continue;
            }
            let declared = signature.params.get(parameter);
            if let Some(expected) = declared {
                accepted = true;
                if let Some(expected) = expected {
                    self.check_type(entry, locals, *expected, true, || {
                        format!("argument `{name}`")
                    })?;
                    // The wrapper's use site checks its declared, possibly widened type.
                    continue;
                }
            }
            if signature.params.is_empty() && signature.rest.is_empty() {
                accepted = true;
                continue;
            }
            for node in &signature.rest {
                if node.tag == "use" {
                    if (declared.is_none()
                        || call_properties(node, (), &[], None).any(|(name, entry, ())| {
                            parameter_name(name) == parameter
                                && self.module.is_parameter_reference(entry, parameter)
                        }))
                        && let Ok(callee) = self.callee(node)
                    {
                        pending.push(callee);
                    }
                } else if declared.is_some() {
                    continue;
                } else if name == "bind:id" && node.tag == "render-slot" {
                    return fail(entry.span, "use `id` for a render slot, not `bind:id`");
                } else if let Some(kind) = property_kind(&node.tag, name, self.module.custom_tags())
                {
                    accepted = true;
                    if self.check_properties {
                        self.check_property(
                            &node.tag,
                            canonical_property(&node.tag, name),
                            kind,
                            entry,
                            locals,
                        )?;
                    }
                } else if self.selector_argument(node, name) {
                    accepted = true;
                }
            }
        }
        if !accepted {
            return fail(entry.span, format!("unknown argument `{name}`"));
        }
        Ok(())
    }

    fn selector_argument(&self, node: &Node, name: &str) -> bool {
        self.module.has_visible_selector_attribute(
            node.span.file_id,
            &node.tag,
            canonical_property(&node.tag, name),
        )
    }

    fn call_locals(&self, index: usize, call: &'a Node, caller: &Locals<'a>) -> Parsed<Locals<'a>> {
        let signature = &self.signatures[&index];
        let implicit = signature.params.is_empty() && signature.rest.is_empty();
        let mut locals = Locals::new();
        for (_, entry, ()) in call_properties(call, (), &[], None) {
            if let Some(name) = use_argument(entry).map(parameter_name)
                && (implicit || signature.params.contains_key(name) || name == "class")
            {
                locals.push((name, self.inferred_type(entry, caller)));
            }
        }
        let declarations = &self.source.declarations[index].children;
        for parameter in declarations.iter().filter(|node| node.tag == "param") {
            let name = parameter.name()?;
            let inferred = if let Some((_, kind)) = locals.iter().rfind(|(local, _)| *local == name)
            {
                *kind
            } else {
                parameter
                    .arg(1)
                    .or_else(|| parameter.prop("default"))
                    .and_then(|entry| self.inferred_type(entry, &locals))
            };
            locals.push((name, signature.params[name].or(inferred)));
        }
        for state in declarations.iter().filter(|node| node.tag == "state") {
            locals.push((state.name()?, DeclaredType::read(state)?));
        }
        Ok(locals)
    }

    fn inferred_type(&self, entry: &Entry, locals: &Locals<'a>) -> Option<DeclaredType<'a>> {
        self.entry_kind(entry, locals).map(|kind| DeclaredType {
            name: kind_name(kind),
            kind,
        })
    }

    fn slot_exports(&self, slot: &'a Node, locals: &Locals<'a>) -> Locals<'a> {
        let mut exports = Locals::new();
        for entry in slot.entries.iter() {
            if let Some(name) = use_argument(entry) {
                exports.retain(|(earlier, _)| *earlier != name);
                exports.push((name, self.inferred_type(entry, locals)));
            }
        }
        exports
    }

    fn call_slot_exports(
        &self,
        index: usize,
        call: &'a Node,
        caller: &Locals<'a>,
        scope: &PartScope<'_>,
    ) -> Parsed<FxHashMap<&'a str, Locals<'a>>> {
        let mut exports = FxHashMap::default();
        if !call.children.is_empty() {
            self.collect_slot_exports(
                &self.source.declarations[index].children,
                &PartScope::callee(call, scope),
                &mut self.call_locals(index, call, caller)?,
                &mut exports,
            )?;
        }
        Ok(exports)
    }

    fn collect_slot_exports(
        &self,
        nodes: &'a [Node],
        scope: &PartScope<'_>,
        locals: &mut Locals<'a>,
        exports: &mut FxHashMap<&'a str, Locals<'a>>,
    ) -> Parsed<()> {
        let mut branch_taken = false;
        for node in nodes {
            if scope.skips(node) || !self.visible_branch(node, scope, &mut branch_taken) {
                continue;
            }
            let count = locals.len();
            match node.tag.as_str() {
                "use" => {
                    if has_slot_projections(&node.children, true) {
                        let bindings =
                            self.call_slot_exports(self.callee(node)?, node, locals, scope)?;
                        for (name, bindings) in bindings {
                            if let Some((projected, skip_named_slots)) = slot_content(node, name) {
                                locals.extend(bindings);
                                self.collect_slot_exports(
                                    projected,
                                    &PartScope {
                                        skip_named_slots,
                                        ..*scope
                                    },
                                    locals,
                                    exports,
                                )?;
                                locals.truncate(count);
                            }
                        }
                    }
                    continue;
                }
                "for" => add_loop_locals(locals, node.loop_inputs()?.1),
                "slot" => {
                    let bindings = self.slot_exports(node, locals);
                    let name = node.name()?;
                    if scope
                        .call
                        .is_some_and(|call| slot_content(call.node, name).is_some())
                    {
                        exports
                            .entry(name)
                            .and_modify(|previous| merge_slot_types(previous, &bindings))
                            .or_insert(bindings);
                        continue;
                    }
                    locals.extend(bindings.iter().copied());
                }
                _ => {}
            }
            self.collect_slot_exports(&node.children, &scope.children(), locals, exports)?;
            locals.truncate(count);
        }
        Ok(())
    }

    fn validate_write(
        &self,
        node: &Node,
        locals: &[(&str, Option<DeclaredType<'a>>)],
    ) -> Parsed<()> {
        let target = super::events::target(node)?;
        let Some(access) = self
            .module
            .expression(&target)
            .and_then(CompiledExpr::path_access)
        else {
            return Ok(());
        };
        let name = node.name()?;
        let entry = node.require_arg(1)?;
        if access.channel.is_some() {
            if let Some(actual) = self.entry_kind(entry, locals)
                && !matches!(actual, ValueKind::I64 | ValueKind::F64)
            {
                return fail(
                    entry.span,
                    format!(
                        "write to `{name}` requires a number, got `{}`",
                        kind_name(actual)
                    ),
                );
            }
        } else if let Some(base) = self.module.symbols.resolve(access.base)
            && let Some(expected) = self.path_type(locals, target.span.file_id, base)
        {
            self.check_type(entry, locals, expected, false, || {
                format!("write to `{name}`")
            })?;
        }
        Ok(())
    }

    fn path_type(
        &self,
        locals: &[(&str, Option<DeclaredType<'a>>)],
        file: u32,
        path: &str,
    ) -> Option<DeclaredType<'a>> {
        let head = path_head(path);
        if let Some((_, kind)) = locals.iter().rfind(|(name, _)| *name == head) {
            return if head == path { *kind } else { None };
        }
        let path_in_file = self.source.canonical_name(file, path);
        if let Some(state) = self.states.get(path_in_file.as_ref()) {
            return *state;
        }
        self.module
            .externs
            .get(path)
            .map(|(external, _)| DeclaredType {
                name: kind_name(external.kind),
                kind: external.kind,
            })
    }

    fn entry_kind(
        &self,
        entry: &Entry,
        locals: &[(&str, Option<DeclaredType<'a>>)],
    ) -> Option<ValueKind> {
        if let Some(value) = constant(self.module, entry) {
            return Some((&value).into());
        }
        self.module.expression(entry)?.static_kind(|symbol| {
            let name = self.module.symbols.resolve(symbol)?;
            if name.starts_with("@slot:") {
                return Some(ValueKind::Bool);
            }
            let kind = |path| {
                self.path_type(locals, entry.span.file_id, path)
                    .map(|value| value.kind)
            };
            kind(name).or_else(|| {
                PathAccess::resolve(name, kind)
                    .ok()?
                    .channel
                    .map(|_| ValueKind::F64)
            })
        })
    }

    fn check_type(
        &self,
        entry: &Entry,
        locals: &[(&str, Option<DeclaredType<'a>>)],
        expected: DeclaredType<'_>,
        widen_parameter: bool,
        subject: impl FnOnce() -> String,
    ) -> Parsed<()> {
        if let Some(actual) = self.entry_kind(entry, locals)
            && actual != expected.kind
            && !(actual == ValueKind::Null && expected.name == "action")
            && !(widen_parameter && expected.kind == ValueKind::F64 && actual == ValueKind::I64)
        {
            return fail(
                entry.span,
                format!(
                    "{} requires `{}`, got `{}`",
                    subject(),
                    expected.name,
                    kind_name(actual)
                ),
            );
        }
        Ok(())
    }

    fn validate_static_parts(&mut self, node: &Node, scope: &PartScope<'_>) -> Parsed<()> {
        let Some(spec) = part_boundary(self.module, &node.tag) else {
            return Ok(());
        };
        let scope = scope.children();
        for part in spec.parts().iter().filter(|part| constrained(part)) {
            let query = PartQuery {
                owner: spec.tag,
                name: part.name,
                placement: part.placement,
                limit: part.min_count.max(1),
            };
            if self.possible_parts(&node.children, &scope, PartParent::Controller, query)?
                < part.min_count
            {
                if let Some(name) = part.required_when
                    && self.possible_parts(
                        &node.children,
                        &scope,
                        PartParent::Controller,
                        PartQuery {
                            name,
                            placement: PartPlacement::Descendant,
                            limit: 1,
                            ..query
                        },
                    )? == 0
                {
                    continue;
                }
                return missing_part(&node.tag, node.span, part);
            }
        }
        Ok(())
    }

    fn validate_part_call(
        &mut self,
        index: usize,
        call: &Node,
        caller: &PartScope<'_>,
    ) -> Parsed<()> {
        if !self.module.custom_tags.iter().any(has_part_constraints)
            || call.children.is_empty() && !self.empty_part_calls.insert(index)
        {
            return Ok(());
        }
        let scope = PartScope::callee(call, caller);
        self.validate_projected_parts(&self.source.declarations[index].children, &scope)
    }

    fn validate_projected_parts(&mut self, nodes: &[Node], scope: &PartScope<'_>) -> Parsed<()> {
        let mut branch_taken = false;
        for node in nodes {
            if scope.skips(node) || !self.visible_branch(node, scope, &mut branch_taken) {
                continue;
            }
            match node.tag.as_str() {
                "use" => self.validate_part_call(self.callee(node)?, node, scope)?,
                "slot" => {
                    if let Some((nodes, projected)) = scope.project(node)? {
                        self.validate_projected_parts(nodes, &projected)?;
                    }
                }
                _ => {
                    self.validate_static_parts(node, scope)?;
                    self.validate_projected_parts(&node.children, &scope.children())?;
                }
            }
        }
        Ok(())
    }

    fn visible_branch(&self, node: &Node, scope: &PartScope<'_>, taken: &mut bool) -> bool {
        if !matches!(node.tag.as_str(), "else-if" | "else") {
            *taken = false;
        }
        if matches!(node.tag.as_str(), "if" | "else-if" | "else") {
            let condition = if node.tag == "else" {
                Some(true)
            } else {
                node.arg(0).and_then(|entry| self.condition(entry, scope))
            };
            let visible = !*taken && condition != Some(false);
            // A matched condition consumes the branch even when `when` hides its body.
            *taken |= condition == Some(true);
            if !visible {
                return false;
            }
        }
        node.prop("when")
            .and_then(|entry| self.condition(entry, scope))
            != Some(false)
    }

    // An unresolved projection may supply parts. Branch alternatives contribute at most the
    // largest arm, while a loop can repeat any part that its body can produce.
    fn possible_parts(
        &mut self,
        nodes: &[Node],
        scope: &PartScope<'_>,
        parent: PartParent<'_>,
        query: PartQuery,
    ) -> Parsed<usize> {
        let mut count = 0_usize;
        let mut branch_max = 0;
        let mut branch_taken = false;
        for node in nodes {
            if scope.skips(node) {
                continue;
            }
            let tag = node.tag.as_str();
            if !matches!(tag, "else-if" | "else") {
                count = count.saturating_add(branch_max);
                branch_max = 0;
            }
            if self.visible_branch(node, scope, &mut branch_taken) {
                let alternative = self.possible_node_parts(node, scope, parent, query)?;
                if matches!(tag, "if" | "else-if" | "else") {
                    branch_max = branch_max.max(alternative);
                } else {
                    count = count.saturating_add(alternative);
                }
            }
            if query.placement == PartPlacement::Descendant
                && count.saturating_add(branch_max) >= query.limit
            {
                return Ok(query.limit);
            }
        }
        Ok(count.saturating_add(branch_max).min(query.limit))
    }

    fn possible_node_parts(
        &mut self,
        node: &Node,
        scope: &PartScope<'_>,
        parent: PartParent<'_>,
        query: PartQuery,
    ) -> Parsed<usize> {
        match node.tag.as_str() {
            "slot" => {
                return match scope.project(node)? {
                    Some((nodes, projected)) => {
                        self.possible_parts(nodes, &projected, parent, query)
                    }
                    None => Ok(if parent.allows(query.placement) {
                        query.limit
                    } else {
                        0
                    }),
                };
            }
            "use" => {
                let index = self.callee(node)?;
                let key = node.children.is_empty().then_some((
                    index,
                    query,
                    matches!(parent, PartParent::Controller),
                    parent.allows(query.placement),
                ));
                if let Some(count) = key.and_then(|key| self.template_parts.get(&key).copied()) {
                    return Ok(count);
                }
                let count = self.possible_parts(
                    &self.source.declarations[index].children,
                    &PartScope::callee(node, scope),
                    parent,
                    query,
                )?;
                if let Some(key) = key {
                    self.template_parts.insert(key, count);
                }
                return Ok(count);
            }
            "for" => {
                return Ok(
                    if self.possible_parts(&node.children, &scope.children(), parent, query)? > 0 {
                        query.limit
                    } else {
                        0
                    },
                );
            }
            "if" | "else-if" | "else" => {
                return self.possible_parts(&node.children, &scope.children(), parent, query);
            }
            _ => {}
        }
        let value = self.static_part(node, scope);
        let name = value
            .as_ref()
            .map_or(PartName::Unknown, |value| PartName::Known(value.as_str()));
        let allowed = parent.allows(query.placement);
        if !allowed && matches!(name, PartName::Known(Some(name)) if name == query.name) {
            return Err(misplaced_part(
                query.owner,
                node.span,
                query.name,
                query.placement,
            ));
        }
        let mut count = usize::from(
            allowed
                && match name {
                    PartName::Unknown => true,
                    PartName::Known(name) => name == Some(query.name),
                },
        );
        if part_boundary(self.module, &node.tag).is_none() {
            count = count.saturating_add(self.possible_parts(
                &node.children,
                &scope.children(),
                parent.for_child(name),
                query,
            )?);
        }
        Ok(count.min(query.limit))
    }

    fn static_part(&self, node: &Node, scope: &PartScope<'_>) -> Option<UiValue> {
        if node.entries.iter().any(is_rest_marker) {
            return None;
        }
        node.entries
            .iter()
            .rfind(|entry| canonical_property(&node.tag, entry.field()) == "part")
            .map_or(Some(UiValue::Null), |entry| self.static_value(entry, scope))
    }

    fn condition(&self, entry: &Entry, scope: &PartScope<'_>) -> Option<bool> {
        match self.static_value(entry, scope)? {
            UiValue::Null => Some(false),
            UiValue::Bool(value) => Some(value),
            _ => None,
        }
    }

    fn static_value(&self, entry: &Entry, scope: &PartScope<'_>) -> Option<UiValue> {
        let Some(call) = scope.call else {
            return constant(self.module, entry);
        };
        known_value(self.module, entry, |name| {
            slot_content(call.node, name).is_some()
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PartQuery {
    owner: &'static str,
    name: &'static str,
    placement: PartPlacement,
    limit: usize,
}

#[derive(Clone, Copy, Default)]
struct PartScope<'a> {
    call: Option<PartCall<'a>>,
    skip_named_slots: bool,
}

#[derive(Clone, Copy)]
struct PartCall<'a> {
    node: &'a Node,
    caller: &'a PartScope<'a>,
}

impl<'a> PartScope<'a> {
    fn callee(node: &'a Node, caller: &'a Self) -> Self {
        Self {
            call: Some(PartCall { node, caller }),
            skip_named_slots: false,
        }
    }

    fn children(self) -> Self {
        Self {
            skip_named_slots: false,
            ..self
        }
    }

    fn skips(self, node: &Node) -> bool {
        matches!(node.tag.as_str(), "param" | "state" | "tokens" | "on")
            || self.skip_named_slots && node.tag == "slot"
    }

    fn project(self, node: &'a Node) -> Parsed<Option<(&'a [Node], Self)>> {
        let Some(call) = self.call else {
            return Ok(None);
        };
        Ok(Some(match slot_content(call.node, node.name()?) {
            Some((nodes, skip_named_slots)) => (
                nodes,
                Self {
                    skip_named_slots,
                    ..*call.caller
                },
            ),
            None => (&node.children, self.children()),
        }))
    }
}

fn slot_content<'a>(call: &'a Node, name: &str) -> Option<(&'a [Node], bool)> {
    let (nodes, owner) = super::expand::projected_slot(&call.children, name)?;
    Some((nodes, owner.is_none()))
}

fn has_slot_projections(nodes: &[Node], named_arguments: bool) -> bool {
    nodes.iter().any(|node| {
        !named_arguments && node.tag == "slot"
            || has_slot_projections(&node.children, node.tag == "use")
    })
}

pub(super) fn known_value(
    module: &CompiledModule,
    entry: &Entry,
    has_slot: impl Fn(&str) -> bool,
) -> Option<UiValue> {
    constant(module, entry).or_else(|| {
        let expression = module.expression(entry)?;
        let slot = |path| module.symbols.resolve(path)?.strip_prefix("@slot:");
        if expression.dependencies().any(|path| slot(path).is_none()) {
            return None;
        }
        let mut resolve = |path| {
            slot(path).map_or(CompiledExpr::Direct(path), |name| {
                CompiledExpr::literal(UiValue::Bool(has_slot(name)))
            })
        };
        Some(expression.substitute(&mut resolve).evaluate(
            &[],
            None,
            &mut EvalScratch::default(),
            None,
        ))
    })
}

fn constant(module: &CompiledModule, entry: &Entry) -> Option<UiValue> {
    match &entry.value {
        PropExpr::Literal(value) => Some(value.clone()),
        PropExpr::Asset(_) => entry.literal(),
        _ => {
            let expression = module.expression(entry)?;
            if let Some(value) = expression.constant() {
                return Some(value.clone());
            }
            expression
                .dependencies()
                .next()
                .is_none()
                .then(|| expression.evaluate(&[], None, &mut EvalScratch::default(), None))
        }
    }
}

fn valid_property_kind(name: &str, expected: PropType, actual: ValueKind) -> bool {
    use PropType::*;
    use ValueKind as K;
    actual == K::Null
        || name == "focus-mode" && actual == K::Bool
        || match expected {
            Any => true,
            Bool => actual == K::Bool,
            Text if name == "value" => true,
            Text | Enum(_) => actual == K::Str,
            Color | Value(K::Color) => matches!(actual, K::Color | K::Str),
            Length => matches!(actual, K::Length | K::I64 | K::F64 | K::Str),
            Scalar if crate::motion::authored_spatial_scalar(name).is_some() => {
                matches!(actual, K::I64 | K::F64 | K::Str)
                    || actual == K::Length
                        && matches!(name, "perspective" | "rotation" | "translate-z")
            }
            Scalar => {
                matches!(actual, K::Length | K::I64 | K::F64)
                    || actual == K::Str && matches!(name, "font-width" | "radial-start-angle")
            }
            Asset => matches!(actual, K::Str | K::Texture),
            Value(K::Length) => matches!(actual, K::Length | K::I64 | K::F64 | K::Str),
            Value(kind) => kind == actual || matches!((kind, actual), (K::F64, K::I64)),
        }
}

fn valid_property_value(name: &str, expected: PropType, value: &UiValue) -> bool {
    use PropType::*;
    let coerced = match expected {
        Color | Value(ValueKind::Color) => {
            Some(super::style::coerce_kind(value.clone(), ValueKind::Color))
        }
        Length | Value(ValueKind::Length) => {
            Some(super::style::coerce_kind(value.clone(), ValueKind::Length))
        }
        _ => None,
    };
    let value = coerced.as_ref().unwrap_or(value);
    if *value == UiValue::Null {
        return true;
    }
    if !super::style::valid_authored_value(name, value) {
        return false;
    }
    match expected {
        Enum(values) => {
            name == "focus-mode" && value.as_bool().is_some()
                || value.as_str().is_some_and(|value| values.contains(&value))
        }
        Color | Value(ValueKind::Color) => value.as_color().is_some(),
        Length if super::style::is_layout_length(name) => true,
        Length | Value(ValueKind::Length) if name != "line-height" => value.length().is_some(),
        _ => valid_property_kind(name, expected, value.into()),
    }
}

fn kind_name(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Null => "null",
        ValueKind::Bool => "bool",
        ValueKind::I64 => "int",
        ValueKind::F64 => "float",
        ValueKind::Str => "string",
        ValueKind::Color => "color",
        ValueKind::Length => "length",
        ValueKind::Vec2 => "vec2",
        ValueKind::Vec3 => "vec3",
        ValueKind::Vec4 => "vec4",
        ValueKind::Texture => "texture",
        ValueKind::List => "list",
        ValueKind::Object => "object",
    }
}

fn missing_part(tag: &str, span: Span, part: &PartSpec) -> Parsed<()> {
    let name = part.name;
    if part.min_count == 1 {
        fail(span, format!("`{tag}` requires part `{name}`"))
    } else {
        fail(
            span,
            format!(
                "`{tag}` requires at least {} `{name}` parts",
                part.min_count
            ),
        )
    }
}

pub(super) fn validate_candidate_parts(module: &CompiledModule, roots: &[Desired]) -> Parsed<()> {
    if module.custom_tags.iter().any(has_part_constraints) {
        validate_parts(module, roots, PartParent::Descendant, None)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum PartName<'a> {
    Known(Option<&'a str>),
    Unknown,
}

#[derive(Clone, Copy)]
enum PartParent<'a> {
    Controller,
    DirectChild(PartName<'a>),
    Descendant,
}

impl PartParent<'_> {
    fn allows(self, placement: PartPlacement) -> bool {
        match placement {
            PartPlacement::Descendant => true,
            PartPlacement::DirectChild => matches!(self, Self::Controller),
            PartPlacement::DirectChildOrChildOf(name) => match self {
                Self::Controller | Self::DirectChild(PartName::Unknown) => true,
                Self::DirectChild(PartName::Known(part)) => part == Some(name),
                Self::Descendant => false,
            },
        }
    }

    fn for_child<'a>(self, name: PartName<'a>) -> PartParent<'a> {
        if matches!(self, Self::Controller) {
            PartParent::DirectChild(name)
        } else {
            PartParent::Descendant
        }
    }
}

fn misplaced_part(
    tag: &str,
    span: Span,
    name: &str,
    placement: PartPlacement,
) -> crate::BlueprintError {
    let parent = match placement {
        PartPlacement::DirectChild => String::new(),
        PartPlacement::DirectChildOrChildOf(name) => format!(" or its `{name}` part"),
        PartPlacement::Descendant => String::new(),
    };
    invalid(
        span,
        format!("part `{name}` must be a direct child of `{tag}`{parent}"),
    )
}

fn constrained(part: &PartSpec) -> bool {
    part.min_count > 0 || part.placement != PartPlacement::Descendant
}

fn has_part_constraints(spec: &TagSpec) -> bool {
    spec.parts().iter().any(constrained)
}

fn part_boundary(module: &CompiledModule, tag: &str) -> Option<TagSpec> {
    module.custom_tag(tag).filter(TagSpec::is_part_boundary)
}

struct PartCount {
    spec: &'static PartSpec,
    count: usize,
    required: bool,
}

struct PartRequirements {
    tag: &'static str,
    span: Span,
    parts: SmallVec<[PartCount; 4]>,
}

impl PartRequirements {
    fn new(spec: TagSpec, span: Span) -> Self {
        Self {
            tag: spec.tag,
            span,
            parts: spec
                .parts()
                .iter()
                .filter(|part| constrained(part))
                .map(|spec| PartCount {
                    spec,
                    count: 0,
                    required: spec.required_when.is_none(),
                })
                .collect(),
        }
    }

    fn observe(&mut self, name: &str, parent: PartParent<'_>, span: Span) -> Parsed<()> {
        for part in &mut self.parts {
            if part.spec.name == name {
                if !parent.allows(part.spec.placement) {
                    return Err(misplaced_part(
                        self.tag,
                        span,
                        part.spec.name,
                        part.spec.placement,
                    ));
                }
                part.count += 1;
            }
            part.required |= part.spec.required_when == Some(name);
        }
        Ok(())
    }

    fn finish(self) -> Parsed<()> {
        for part in self.parts {
            if part.required && part.count < part.spec.min_count {
                return missing_part(self.tag, self.span, part.spec);
            }
        }
        Ok(())
    }
}

fn validate_parts(
    module: &CompiledModule,
    children: &[Desired],
    parent: PartParent<'_>,
    mut enclosing: Option<&mut PartRequirements>,
) -> Parsed<()> {
    for Desired { node, children, .. } in children {
        let name = node.style.part.as_deref();
        if let (Some(name), Some(parts)) = (name, enclosing.as_deref_mut()) {
            parts.observe(name, parent, node.span)?;
        }
        if let Some(spec) = part_boundary(module, &node.tag) {
            let mut parts = PartRequirements::new(spec, node.span);
            validate_parts(module, children, PartParent::Controller, Some(&mut parts))?;
            parts.finish()?;
        } else {
            validate_parts(
                module,
                children,
                parent.for_child(PartName::Known(name)),
                enclosing.as_deref_mut(),
            )?;
        }
    }
    Ok(())
}

/// Validates a batch of proposed selector part names against their owning controllers.
pub(super) fn validate_part_changes(
    module: &CompiledModule,
    tree: &UiTree,
    nodes: &SparseSecondaryMap<NodeId, MountedNode>,
    exiting: &FxHashSet<NodeId>,
    proposed: &FxHashMap<NodeId, Option<SmolStr>>,
) -> Parsed<()> {
    let live = LiveParts {
        module,
        tree,
        nodes,
        exiting,
        proposed,
    };
    let mut controllers = FxHashSet::default();
    let mut pending = SmallVec::<[_; 4]>::new();
    for &id in proposed.keys() {
        if exiting.contains(&id) {
            continue;
        }
        let mut ancestor = tree.parent(id);
        while let Some(id) = ancestor {
            let Some(node) = nodes.get(id).filter(|_| !exiting.contains(&id)) else {
                break;
            };
            if let Some(spec) = part_boundary(module, &node.tag) {
                if has_part_constraints(&spec) && controllers.insert(id) {
                    pending.push((id, spec, node.span));
                }
                break;
            }
            ancestor = tree.parent(id);
        }
    }
    pending.sort_unstable_by_key(|&(id, _, _)| id);
    for (id, spec, span) in pending {
        let mut parts = PartRequirements::new(spec, span);
        live.visit(tree.children(id), PartParent::Controller, &mut parts)?;
        parts.finish()?;
    }
    Ok(())
}

struct LiveParts<'a> {
    module: &'a CompiledModule,
    tree: &'a UiTree,
    nodes: &'a SparseSecondaryMap<NodeId, MountedNode>,
    exiting: &'a FxHashSet<NodeId>,
    proposed: &'a FxHashMap<NodeId, Option<SmolStr>>,
}

impl LiveParts<'_> {
    fn visit(
        &self,
        children: &[NodeId],
        parent: PartParent<'_>,
        parts: &mut PartRequirements,
    ) -> Parsed<()> {
        for &id in children {
            let Some(node) = self.nodes.get(id).filter(|_| !self.exiting.contains(&id)) else {
                continue;
            };
            let name = self
                .proposed
                .get(&id)
                .unwrap_or(&node.style.part)
                .as_deref();
            if let Some(name) = name {
                parts.observe(name, parent, node.span)?;
            }
            if part_boundary(self.module, &node.tag).is_none() {
                self.visit(
                    self.tree.children(id),
                    parent.for_child(PartName::Known(name)),
                    parts,
                )?;
            }
        }
        Ok(())
    }
}
