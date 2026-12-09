use std::rc::Rc;

use fret_core::{NodeId, UiTree};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    CompiledModule, Desired, MountedNode, Template,
    expand::{
        call_instance_child, call_properties, event_binders, forwards_rest, is_rest_marker,
        match_arms, match_tests, pack, projected_content, slot_arguments,
    },
    is_flow,
};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintError, BlueprintNode as Node, Parsed, PropExpr,
    SourceSpan as Span, SpanCheck, UiBlueprint, fail, invalid, namespace_segment, parameter_name,
    path_head, use_argument,
};
use crate::expr::{CompiledExpr, EvalScratch, PathAccess};
use crate::schema::{
    BUILTIN_TAGS, ControlAttachError, ControlAttachErrorKind, PartPlacement, PartSpec, PortKind,
    PropType, TagSpec, canonical_property, property_kind,
};
use crate::{PathId, UiValue, ValueKind};

#[derive(Clone, Copy)]
struct DeclaredType<'a> {
    name: &'a str,
    kind: ValueKind,
    row: Option<&'a Node>,
    nullable: bool,
}

impl<'a> DeclaredType<'a> {
    fn read(node: &'a Node) -> Parsed<Option<Self>> {
        let Some(entry) = node.prop("type") else {
            return Ok(None);
        };
        let name = entry.require_text("expected a type name")?;
        let name = node
            .text("@type")
            .filter(|ty| ty.trim_end_matches('?') == "RowKey")
            .unwrap_or(name);
        let kind = match name.trim_end_matches('?') {
            "RowKey" => ValueKind::Null,
            "any" => return Ok(None),
            "action" => ValueKind::Str,
            name => ValueKind::named(name)
                .ok_or_else(|| invalid(entry.span, format!("unknown type `{name}`")))?,
        };
        Ok(Some(Self {
            name,
            kind,
            row: None,
            nullable: name.ends_with('?'),
        }))
    }
}

type Local<'a> = (&'a str, Option<DeclaredType<'a>>);
type Locals<'a> = SmallVec<[Local<'a>; 8]>;
type SlotExports<'a> = FxHashMap<&'a str, Locals<'a>>;

enum VisitStep<'a> {
    Block {
        children: std::slice::Iter<'a, Node>,
        restore: usize,
        implicit: bool,
    },
    Call {
        call: &'a Node,
        children: std::slice::Iter<'a, Node>,
        exports: SlotExports<'a>,
        visited_implicit: bool,
    },
}

type ValidationStack<'a> = SmallVec<[VisitStep<'a>; 8]>;

fn projected_argument(node: &Node) -> bool {
    !node.slot_input() && !call_instance_child(node)
}

fn add_loop_locals<'a>(locals: &mut Locals<'a>, node: &'a Node) -> Parsed<()> {
    let (_, item, key) = node.loop_inputs()?;
    let name = node
        .prop("item-type")
        .map(|entry| entry.require_text("expected an item type"))
        .transpose()?;
    let fields = || {
        node.entries
            .iter()
            .filter_map(|entry| Some((entry.field().strip_prefix("field:")?, entry)))
    };
    let name = name.or_else(|| fields().next().map(|_| "object"));
    let kind = name
        .map(|name| {
            ValueKind::named(name)
                .ok_or_else(|| invalid(node.span, format!("unknown loop item type `{name}`")))
        })
        .transpose()?;
    let mut seen = FxHashSet::default();
    for (field, entry) in fields() {
        if kind != Some(ValueKind::Object)
            || !field.split('.').all(namespace_segment)
            || !seen.insert(field)
            || entry.as_str().and_then(ValueKind::named).is_none()
        {
            return fail(
                entry.span,
                format!("invalid or duplicate loop field `{field}`"),
            );
        }
    }
    let declared = name.zip(kind).map(|(name, kind)| DeclaredType {
        name,
        kind,
        row: Some(node),
        nullable: false,
    });
    if let Some(row) = declared {
        let key_kind = if key.is_empty() || key == "self" && row.kind != ValueKind::Object {
            Some(row.kind)
        } else {
            loop_path_kind(node, row.kind, key)
        };
        if !matches!(
            key_kind,
            Some(
                ValueKind::I64
                    | ValueKind::U64
                    | ValueKind::F64
                    | ValueKind::Str
                    | ValueKind::Bool
                    | ValueKind::Texture
            )
        ) && (row.kind != ValueKind::Object || !seen.is_empty())
        {
            return fail(
                node.prop("key").map_or(node.span, |entry| entry.span),
                format!("loop key `{key}` must name a string, integer, bool, or texture"),
            );
        }
    }
    if item != "_" {
        locals.push((item, declared));
    }
    if let Some(index) = node.text("@index").filter(|name| *name != "_") {
        locals.push((
            index,
            Some(DeclaredType {
                name: "int",
                kind: ValueKind::I64,
                row: None,
                nullable: false,
            }),
        ));
    }
    Ok(())
}

pub(super) fn loop_path_kind(node: &Node, kind: ValueKind, path: &str) -> Option<ValueKind> {
    if path.is_empty() {
        return Some(kind);
    }
    if kind != ValueKind::Object {
        return None;
    }
    node.entries.iter().find_map(|entry| {
        let field = entry.field().strip_prefix("field:")?;
        if field == path {
            return entry.as_str().and_then(ValueKind::named);
        }
        field
            .strip_prefix(path)
            .is_some_and(|suffix| suffix.starts_with('.'))
            .then_some(ValueKind::Object)
    })
}

fn merge_slot_types<'a>(previous: &mut Locals<'a>, next: &Locals<'a>) {
    for (name, kind) in previous.iter_mut() {
        let next_kind = next
            .iter()
            .find(|(other, _)| other == name)
            .and_then(|(_, kind)| *kind);
        if kind.map(|value| (value.kind, value.row.map(|row| row.span)))
            != next_kind.map(|value| (value.kind, value.row.map(|row| row.span)))
        {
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
    required: Vec<&'a Node>,
    slots: FxHashSet<&'a str>,
    rest: SmallVec<[&'a Node; 2]>,
    events: FxHashSet<&'a str>,
}

impl<'a> Signature<'a> {
    fn read(nodes: &'a [Node]) -> Parsed<Self> {
        let mut signature = Self::default();
        for node in nodes {
            match node.tag.as_str() {
                "param" => {
                    signature
                        .params
                        .insert(node.name()?, DeclaredType::read(node)?);
                    if node.flag("required") {
                        signature.required.push(node);
                    }
                }
                "event" => {
                    let name = node.name()?;
                    node.span
                        .ensure(signature.events.insert(name), "duplicate template event")?;
                }
                _ => {}
            }
        }
        let mut pending: SmallVec<_> = nodes.iter().collect::<SmallVec<[&Node; 8]>>();
        while let Some(node) = pending.pop() {
            if node.tag == "slot" {
                signature.slots.insert(node.name()?);
            }
            if node.tag == "use" {
                for child in &node.children {
                    if child.flag("@slot-relay") {
                        signature.slots.insert(child.name()?);
                    } else if child.slot_input() {
                        pending.extend(&child.children);
                    } else {
                        pending.push(child);
                    }
                }
            } else if projected_content(node) {
                pending.extend(&node.children);
            }
        }
        let mut forwarding: SmallVec<[_; 8]> = nodes.iter().collect();
        while let Some(node) = forwarding.pop() {
            if matches!(node.tag.as_str(), "if" | "else-if" | "else" | "match") {
                forwarding.extend(&node.children);
            } else {
                if (node.tag == "use" || !is_flow(&node.tag))
                    && node.entries.iter().any(is_rest_marker)
                {
                    signature.rest.push(node);
                }
                if node.tag != "use" {
                    forwarding.extend(&node.children);
                }
            }
        }
        Ok(signature)
    }
}

pub(super) fn validate_source(module: &CompiledModule, source: &UiBlueprint) -> Parsed<()> {
    SourceValidation::new(module, source, false)?.declarations()
}

pub(super) fn validate_control_descriptors(tags: &[TagSpec]) -> Parsed<()> {
    for (index, tag) in tags.iter().enumerate() {
        if tags[..index]
            .iter()
            .any(|prior| prior.same_id(tag) && !prior.is_compatible_with(tag))
        {
            return fail(
                Span::default(),
                format!("conflicting descriptors for tag `{}`", tag.tag),
            );
        }
        if !tag.property_coercions.is_empty()
            || !tag.port_domains.is_empty()
            || !tag.template_ref_props.is_empty()
            || tag.virtual_source_policy != crate::schema::VirtualSourcePolicy::Adapter
            || tag.reset_contract.is_some()
            || tag.root_part.is_some()
            || tag.adapters.is_some()
        {
            let descriptor = tag
                .authoring_descriptor()
                .unwrap_or_else(|| tag.descriptor("fret", 1, tag.tag));
            crate::schema::validate_descriptor(&descriptor)
                .map_err(|error| invalid(Span::default(), error.to_string()))?;
        }
        let mut projections = FxHashSet::default();
        for projection in tag.projections() {
            if !projections.insert(projection.part) {
                return fail(
                    Span::default(),
                    format!(
                        "`{}` has duplicate projections for {:?}",
                        tag.tag, projection.part
                    ),
                );
            }
        }
        for port in tag
            .ports()
            .iter()
            .filter(|port| port.kind != PortKind::Action)
        {
            if port.phase == crate::schema::PortPhase::Presence
                && (port.kind != PortKind::Bool
                    || !tag.property(port.name).is_some_and(|prop| {
                        matches!(prop.kind, PropType::Bool | PropType::Value(ValueKind::Bool))
                    }))
            {
                return fail(
                    Span::default(),
                    format!("`{}` has an invalid presence port `{}`", tag.tag, port.name),
                );
            }
            if let Some(name) = port.default_prop
                && (name == port.name
                    || !tag
                        .property(name)
                        .zip(tag.property(port.name))
                        .is_some_and(|(default, value)| default.kind == value.kind))
            {
                return fail(
                    Span::default(),
                    format!(
                        "`{}` port `{}` has invalid default_prop `{name}`",
                        tag.tag, port.name
                    ),
                );
            }
        }
        let metadata = tag.control_metadata();
        let references = [
            ("focus_owner", metadata.focus_owner),
            (
                "active_descendant_target",
                metadata.active_descendant_target,
            ),
        ]
        .into_iter()
        .filter_map(|(field, part)| Some((field, part?)))
        .chain(
            metadata
                .keyed_parts
                .iter()
                .map(|&part| ("keyed_parts", part)),
        )
        .chain(
            tag.projections()
                .iter()
                .filter_map(|projection| Some(("projections", projection.part?))),
        );
        for (field, part) in references {
            if !tag.parts().iter().any(|declared| declared.name == part.0) {
                return fail(
                    Span::default(),
                    format!(
                        "`{}` control descriptor `{field}` references undeclared part `{}`",
                        tag.tag, part.0,
                    ),
                );
            }
        }
        for part in tag.parts().iter().filter(|part| part.paired_key.is_some()) {
            let counterpart = part.paired_key.unwrap_or_default();
            if counterpart == part.name
                || ![part.name, counterpart]
                    .into_iter()
                    .all(|name| metadata.keyed_parts.iter().any(|part| part.0 == name))
            {
                return fail(
                    Span::default(),
                    format!(
                        "`{}` has invalid keyed-part pairing `{}` / `{counterpart}`",
                        tag.tag, part.name
                    ),
                );
            }
        }
    }
    Ok(())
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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct WriteDomain {
    kind: ValueKind,
    row_key: bool,
    nullable: bool,
}

impl WriteDomain {
    pub(super) fn for_port(module: &CompiledModule, node: &Node, name: &str) -> Option<Self> {
        let spec = module.custom_tag(&node.tag)?;
        let port = spec
            .ports()
            .iter()
            .find(|port| port.name == name && port.request_action.is_some())?;
        let flag = |name| node.prop(name).and_then(|entry| constant(module, entry));
        let domain = spec.port_domain(name);
        let row_key = domain.is_some_and(|domain| domain.row_key);
        let kind = if row_key {
            ValueKind::Null
        } else {
            match port.kind {
                PortKind::Number
                    if domain
                        .and_then(|domain| domain.integer_prop)
                        .is_some_and(|name| flag(name) == Some(UiValue::Bool(true))) =>
                {
                    ValueKind::I64
                }
                PortKind::Number => ValueKind::F64,
                PortKind::Bool => ValueKind::Bool,
                PortKind::String => ValueKind::Str,
                PortKind::Value | PortKind::Scalar => spec.property(name)?.kind.value_kind()?,
                PortKind::Action => return None,
            }
        };
        let nullable = domain
            .and_then(|domain| domain.nullable_prop)
            .is_some_and(|name| {
                node.prop(name).is_some() && flag(name) != Some(UiValue::Bool(false))
            });
        Some(Self {
            kind,
            row_key,
            nullable,
        })
    }

    pub(super) fn accepts_destination(self, mut accepts: impl FnMut(&UiValue) -> bool) -> bool {
        let accepts_value = if self.row_key {
            // The destination can select a single key representation. The store checks
            // each actual key on write, preserving the destination's declared type.
            [
                UiValue::from("key"),
                UiValue::I64(0),
                UiValue::U64(u64::MAX),
            ]
            .iter()
            .any(&mut accepts)
        } else {
            let sample = match self.kind {
                ValueKind::F64 => Some(UiValue::F64(0.0)),
                ValueKind::I64 => Some(UiValue::I64(0)),
                _ => None,
            };
            sample.as_ref().is_none_or(&mut accepts)
        };
        accepts_value && (!self.nullable || accepts(&UiValue::Null))
    }

    fn check(self, target: DeclaredType<'_>, span: Span) -> Parsed<()> {
        let target_row_key = target.name.trim_end_matches('?') == "RowKey";
        let is_key_kind = |kind| matches!(kind, ValueKind::I64 | ValueKind::U64 | ValueKind::Str);
        let accepts = if self.row_key {
            target_row_key || is_key_kind(target.kind)
        } else if target_row_key {
            is_key_kind(self.kind)
        } else {
            target.kind == self.kind || target.kind == ValueKind::F64 && self.kind == ValueKind::I64
        };
        if accepts && (!self.nullable || target.nullable) {
            return Ok(());
        }
        fail(
            span,
            format!(
                "two-way write domain `{}`{} is incompatible with target `{}`",
                if self.row_key {
                    "RowKey"
                } else {
                    kind_name(self.kind)
                },
                if self.nullable { " or null" } else { "" },
                target.name,
            ),
        )
    }
}

type ParameterSite<'a> = (usize, &'a str);

#[derive(Clone, Copy)]
enum WriteConsumer<'a> {
    Port(WriteDomain),
    Parameter(ParameterSite<'a>),
}

struct WriteUse<'a> {
    consumer: WriteConsumer<'a>,
    target: Option<DeclaredType<'a>>,
    parameter: Option<ParameterSite<'a>>,
    span: Span,
}

struct SourceValidation<'a> {
    module: &'a CompiledModule,
    source: &'a UiBlueprint,
    check_properties: bool,
    signatures: FxHashMap<usize, Signature<'a>>,
    states: FxHashMap<SmolStr, Option<DeclaredType<'a>>>,
    empty_part_calls: FxHashSet<usize>,
    template_parts: FxHashMap<(usize, PartQuery, bool, bool), usize>,
    write_uses: Vec<WriteUse<'a>>,
    active_template: usize,
    parameters: FxHashMap<&'a str, (usize, &'a Node)>,
    local_states: FxHashMap<&'a str, usize>,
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
            write_uses: Vec::new(),
            active_template: 0,
            parameters: FxHashMap::default(),
            local_states: FxHashMap::default(),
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
        for (index, node) in self.source.declarations.iter().enumerate() {
            match node.tag.as_str() {
                "template" => self.template(index, node)?,
                "state" => self.default(node, &[])?,
                _ => {}
            }
        }
        self.check_write_domains()
    }

    fn template(&mut self, index: usize, template: &'a Node) -> Parsed<()> {
        self.active_template = index;
        self.parameters.clear();
        self.local_states.clear();
        {
            self.check_slot_topology(&template.children)?;
            self.check_anchor_slots(&template.children)?;
        }
        if template.prop("@props-pack").is_some() {
            let bounds = self.topology_bounds(
                &template.children,
                PartScope::default(),
                &mut |node, _| {
                    let receivers = node
                        .entries
                        .iter()
                        .filter(|entry| is_rest_marker(entry))
                        .take(2)
                        .count() as u8;
                    Ok(BoundLeaf::Value((receivers, receivers)))
                },
                true,
            )?;
            template.span.ensure(
                bounds == (1, 1),
                "Props requires exactly one receiver on every branch",
            )?;
        }
        let mut locals = Locals::new();
        let mut names = FxHashSet::default();
        for node in template.children.iter().filter(|node| {
            matches!(
                node.tag.as_str(),
                "param" | "state" | "computed" | "out" | "consume"
            )
        }) {
            let name = node.text("as").unwrap_or(node.name()?);
            if !(node.tag == "consume" || namespace_segment(name)) || !names.insert(name) {
                return fail(
                    node.span,
                    format!("invalid or duplicate template declaration `{name}`"),
                );
            }
            match node.tag.as_str() {
                "param" => {
                    self.parameters.insert(name, (locals.len(), node));
                }
                "state" => {
                    self.local_states.insert(name, locals.len());
                }
                _ => {}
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
                "param" | "event" => {}
                "state" | "computed" | "out" => self.default(node, &locals)?,
                "let" => self.bind_let(node, &mut locals)?,
                _ => self.visit(node, &mut locals)?,
            }
        }
        Ok(())
    }

    fn bind_let(&self, node: &'a Node, locals: &mut Locals<'a>) -> Parsed<()> {
        self.default(node, locals)?;
        let name = node.name()?;
        if name != "_" {
            let value = node.require_arg(1)?;
            let kind = DeclaredType::read(node)?.or_else(|| self.inferred_type(value, locals));
            locals.push((name, kind));
        }
        Ok(())
    }

    fn enter_block(
        &self,
        children: &'a [Node],
        locals: &mut Locals<'a>,
        restore: usize,
        implicit: bool,
        pending: &mut ValidationStack<'a>,
    ) {
        for child in children
            .iter()
            .filter(|node| node.tag == "consume" && (!implicit || projected_argument(node)))
        {
            if let Some(alias) = child.text("as") {
                let ty = self.module.type_tables.get(child.span).and_then(|ty| {
                    let (kind, nullable) = ty.storage();
                    let (name, kind) = if ty.is_row_key() {
                        ("RowKey", ValueKind::Null)
                    } else {
                        (kind_name(kind?), kind?)
                    };
                    Some(DeclaredType {
                        name,
                        kind,
                        row: None,
                        nullable,
                    })
                });
                locals.push((alias, ty));
            }
        }
        pending.push(VisitStep::Block {
            children: children.iter(),
            restore,
            implicit,
        });
    }

    fn add_pattern_locals(&self, node: &Node, locals: &mut Locals<'a>) {
        if let Some(pattern) = self.module.type_tables.pattern(node.span) {
            locals.extend(pattern.bindings().iter().map(|binding| {
                let ty = binding.ty;
                (
                    binding.name.as_str(),
                    Some(DeclaredType {
                        name: kind_name(ty.kind),
                        kind: ty.kind,
                        nullable: ty.nullable,
                        row: None,
                    }),
                )
            }));
        }
    }

    fn default(&self, node: &Node, locals: &[(&str, Option<DeclaredType<'a>>)]) -> Parsed<()> {
        if let Some(expected) = DeclaredType::read(node)?
            && let Some(entry) = node.arg(1).or_else(|| node.prop("default"))
        {
            let name = node.name()?;
            self.check_type(entry, locals, expected, true, || {
                format!("default of `{name}`")
            })?;
        }
        Ok(())
    }

    fn check_slot_topology(&self, nodes: &[Node]) -> Parsed<()> {
        fn dependencies<'a>(
            module: &'a CompiledModule,
            entry: &Entry,
        ) -> impl Iterator<Item = &'a str> {
            module
                .expression(entry)
                .into_iter()
                .flat_map(|expr| expr.dependencies())
                .filter_map(|path| {
                    module
                        .symbols
                        .resolve(path)?
                        .strip_prefix("@slot_has_output:")
                })
        }
        struct Block<'a> {
            nodes: std::slice::Iter<'a, Node>,
            controls: Vec<&'a str>,
            branch: Vec<&'a str>,
            result: Vec<&'a str>,
            owner: Option<&'a Node>,
        }

        let mut graph = FxHashMap::<&str, Vec<&str>>::default();
        let mut pending = SmallVec::<[_; 8]>::new();
        pending.push(Block {
            nodes: nodes.iter(),
            controls: Vec::new(),
            branch: Vec::new(),
            result: Vec::new(),
            owner: None,
        });
        while let Some(block) = pending.last_mut() {
            let Some(node) = block.nodes.find(|node| projected_content(node)) else {
                let block = pending.pop().expect("active block");
                if let (Some(parent), Some(node)) = (pending.last_mut(), block.owner) {
                    if node.tag == "slot" {
                        graph
                            .entry(node.name()?)
                            .or_default()
                            .extend(block.controls.iter().chain(&block.result).copied());
                    }
                    parent.result.extend(block.controls);
                    if is_flow(&node.tag) {
                        parent.result.extend(block.result);
                    }
                }
                continue;
            };
            if !matches!(node.tag.as_str(), "else-if" | "else") {
                block.branch.clear();
            }
            if matches!(node.tag.as_str(), "if" | "else-if") {
                block
                    .branch
                    .extend(dependencies(self.module, node.require_arg(0)?));
            }
            let mut controls = block.controls.clone();
            controls.extend(block.branch.iter().copied());
            controls.extend(
                node.prop("when")
                    .into_iter()
                    .flat_map(|entry| dependencies(self.module, entry)),
            );
            if node.tag == "match" {
                controls
                    .extend(match_tests(node).flat_map(|entry| dependencies(self.module, entry)));
            }
            if node.tag == "for" {
                controls.extend(
                    node.prop("in")
                        .into_iter()
                        .flat_map(|entry| dependencies(self.module, entry)),
                );
            }
            if node.tag == "use" {
                for relay in node.children.iter().filter(|node| node.flag("@slot-relay")) {
                    graph
                        .entry(relay.name()?)
                        .or_default()
                        .extend(controls.iter().copied());
                }
                block.result.extend(controls);
            } else if node.children.is_empty() {
                if node.tag == "slot" {
                    graph
                        .entry(node.name()?)
                        .or_default()
                        .extend(controls.iter().copied());
                }
                block.result.extend(controls);
            } else {
                pending.push(Block {
                    nodes: node.children.iter(),
                    controls,
                    branch: Vec::new(),
                    result: Vec::new(),
                    owner: Some(node),
                });
            }
        }

        let mut active = FxHashSet::default();
        let mut done = FxHashSet::default();
        let mut pending = SmallVec::<[_; 8]>::new();
        for &name in graph.keys() {
            pending.push((name, false));
            while let Some((name, exiting)) = pending.pop() {
                if exiting {
                    active.remove(name);
                    done.insert(name);
                } else if !done.contains(name) {
                    if !active.insert(name) {
                        return fail(
                            nodes.first().map_or(Span::default(), |node| node.span),
                            "cyclic slot_has_output dependency",
                        );
                    }
                    pending.push((name, true));
                    if let Some(edges) = graph.get(name) {
                        pending.extend(edges.iter().rev().map(|&edge| (edge, false)));
                    }
                }
            }
        }
        Ok(())
    }

    fn check_anchor_slots(&self, nodes: &[Node]) -> Parsed<()> {
        struct Block<'a> {
            nodes: std::slice::Iter<'a, Node>,
            owner: Option<(&'a Node, TagSpec, usize)>,
            restore: usize,
        }
        let mut ancestors = SmallVec::<[_; 8]>::new();
        let mut pending = SmallVec::<[_; 8]>::new();
        pending.push(Block {
            nodes: nodes.iter(),
            owner: None,
            restore: 0,
        });
        while let Some(block) = pending.last_mut() {
            let Some(node) = block.nodes.find(|node| projected_content(node)) else {
                ancestors.truncate(block.restore);
                pending.pop();
                continue;
            };
            let owner = block.owner;
            if node.flag("@slot-anchor") {
                node.span.ensure(
                    node.authored_id().is_some(),
                    "anchor slot requires a unique wrapper handle and part",
                )?;
                node.span.ensure(
                    owner.is_some_and(|(controller, spec, base)| {
                        let parents = &ancestors[base..];
                        controller.prop("trigger-wrapper").is_some_and(|policy| {
                            self.condition(policy, &PartScope::default()) != Some(false)
                        }) && spec.property("trigger-wrapper").is_some()
                            && node.text("part") == Some("trigger")
                            && spec.parts().iter().any(|spec| {
                                spec.name == "trigger"
                                    && allows_part(
                                        spec.placement,
                                        parents.is_empty(),
                                        parents.len() == 1,
                                        parents.iter().rev().copied(),
                                    )
                            })
                    }),
                    "anchor slot requires descriptor-approved trigger-wrapper placement",
                )?;
            }
            if !node.children.is_empty() {
                let restore = ancestors.len();
                let owner = if let Some(spec) = self
                    .module
                    .custom_tag(&node.tag)
                    .filter(|spec| !spec.parts().is_empty())
                {
                    Some((node, spec, restore))
                } else {
                    if owner.is_some() && !is_flow(&node.tag) {
                        ancestors.push(PartName::Known(node.text("part")));
                    }
                    owner
                };
                pending.push(Block {
                    nodes: node.children.iter(),
                    owner,
                    restore,
                });
            }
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
        let mut pending = ValidationStack::new();
        self.visit_node(node, locals, &mut pending)?;
        while let Some(step) = pending.last_mut() {
            match step {
                VisitStep::Block {
                    children,
                    restore,
                    implicit,
                } => {
                    let child = children.find(|node| !*implicit || projected_argument(node));
                    if let Some(child) = child {
                        if child.tag == "let" {
                            self.bind_let(child, locals)?;
                        } else {
                            self.visit_node(child, locals, &mut pending)?;
                        }
                    } else {
                        locals.truncate(*restore);
                        pending.pop();
                    }
                }
                VisitStep::Call {
                    call,
                    children,
                    exports,
                    visited_implicit,
                } => {
                    let Some(child) = children.next() else {
                        pending.pop();
                        continue;
                    };
                    if call_instance_child(child) {
                        self.visit_node(child, locals, &mut pending)?;
                        continue;
                    }
                    let named = child.slot_input();
                    let (name, content) = if named {
                        (child.name()?, child.children.as_slice())
                    } else {
                        if std::mem::replace(visited_implicit, true) {
                            continue;
                        }
                        ("default", call.children.as_slice())
                    };
                    let restore = locals.len();
                    if let Some(exports) = exports.get(name) {
                        locals.extend(self.projected_bindings(named.then_some(child), exports)?);
                    }
                    self.enter_block(content, locals, restore, !named, &mut pending);
                }
            }
        }
        Ok(())
    }

    fn visit_node(
        &mut self,
        node: &'a Node,
        locals: &mut Locals<'a>,
        pending: &mut ValidationStack<'a>,
    ) -> Parsed<()> {
        let count = locals.len();
        if locals
            .iter()
            .any(|(_, kind)| kind.is_some_and(|kind| kind.row.is_some()))
        {
            for entry in node.entries.iter() {
                let reads_row = self.check_loop_accesses(entry, locals)?;
                if reads_row
                    && !self.check_properties
                    && !is_flow(&node.tag)
                    && let Some(kind) =
                        property_kind(&node.tag, entry.field(), self.module.custom_tags())
                {
                    self.check_property(
                        &node.tag,
                        canonical_property(&node.tag, entry.field()),
                        kind,
                        entry,
                        locals,
                    )?;
                }
                if reads_row
                    && (entry.field() == "when" || matches!(node.tag.as_str(), "if" | "else-if"))
                    && let Some(actual) = self.entry_kind(entry, locals)
                    && actual != ValueKind::Bool
                    && actual != ValueKind::Null
                {
                    return fail(
                        entry.span,
                        format!("condition expects `bool`, got `{}`", kind_name(actual)),
                    );
                }
            }
        }
        match node.tag.as_str() {
            "tokens" | "@choreography" => return Ok(()),
            "use" => {
                let index = self.callee(node)?;
                self.check_call(node, index)?;
                {
                    self.check_pack(node, index, locals)?;
                }
                for (_, entry, ()) in call_properties(node, (), &[], None) {
                    if let Some(name) = use_argument(entry) {
                        self.check_argument(index, name, entry, locals)?;
                        let name = parameter_name(name);
                        if let Some((name, _)) = self.signatures[&index].params.get_key_value(name)
                        {
                            self.record_write_use(
                                node,
                                entry,
                                locals,
                                WriteConsumer::Parameter((index, name)),
                            );
                        }
                    }
                }
                let scope = PartScope::default();
                if !self.check_properties {
                    self.validate_part_call(index, node, &scope)?;
                }
                if !node.children.is_empty() {
                    pending.push(VisitStep::Call {
                        call: node,
                        children: node.children.iter(),
                        exports: self.call_slot_exports(index, node, locals, &scope)?,
                        visited_implicit: false,
                    });
                }
                return Ok(());
            }
            "slot" => locals.extend(self.slot_exports(node, locals)),
            "for" => {
                let (input, _, _) = node.loop_inputs()?;
                if let Some(actual) = self.entry_kind(input, locals)
                    && !matches!(actual, ValueKind::List | ValueKind::Null)
                {
                    return fail(
                        input.span,
                        format!("`for` requires a `list`, got `{}`", kind_name(actual)),
                    );
                }
                add_loop_locals(locals, node)?;
            }
            "set" | "write-intent" => self.validate_write(node, locals)?,
            "param" | "state" | "computed" => {
                return fail(node.span, "declaration must be a direct template child");
            }
            "on" => {
                for (field, binder) in event_binders(node) {
                    let kind = self.module.type_tables.get(node.span).and_then(|ty| {
                        let ty = match field {
                            Some(field) => ty.field(field)?,
                            None => ty,
                        };
                        let (kind, nullable) = ty.storage();
                        let kind = kind?;
                        Some(DeclaredType {
                            name: kind_name(kind),
                            kind,
                            row: None,
                            nullable,
                        })
                    });
                    locals.push((binder, kind));
                }
            }
            "match-arm" | "event-arm" => self.add_pattern_locals(node, locals),
            "event-if" | "event-match" | "emit" | "provide" | "consume" => {}
            "style" | "@root" => return Ok(()),
            _ if !is_flow(&node.tag) && (self.check_properties || node.tag == "render-slot") => {
                self.element_properties(node, locals)?
            }
            _ if !self.check_properties => {
                self.validate_static_parts(node, &PartScope::default())?
            }
            _ => {}
        }
        if !is_flow(&node.tag) {
            for entry in node.entries.iter() {
                let name = canonical_property(&node.tag, parameter_name(entry.field()));
                if !self.check_properties
                    && let Some(spec) = self.module.custom_tag(&node.tag)
                    && (spec.property_coercion(name).is_some() || spec.is_row_key_property(name))
                    && let Some(kind) = spec.authored_property_kind(name)
                {
                    self.check_property(&node.tag, name, kind, entry, locals)?;
                }
                if let Some(domain) = WriteDomain::for_port(self.module, node, name) {
                    if (entry.field().starts_with("bind:")
                        || entry
                            .annotation
                            .as_deref()
                            .is_some_and(|mode| mode.starts_with("@forward:")))
                        && let Some(kind) =
                            property_kind(&node.tag, name, self.module.custom_tags())
                    {
                        let read_kind = match (kind, domain.kind) {
                            (PropType::Scalar, ValueKind::I64 | ValueKind::F64) => {
                                PropType::Value(ValueKind::F64)
                            }
                            _ => kind,
                        };
                        self.check_property(&node.tag, name, read_kind, entry, locals)?;
                    }
                    self.record_write_use(node, entry, locals, WriteConsumer::Port(domain));
                }
            }
        }
        if node.children.is_empty() {
            locals.truncate(count);
        } else {
            self.enter_block(&node.children, locals, count, false, pending);
        }
        Ok(())
    }

    fn check_call(&self, call: &'a Node, index: usize) -> Parsed<()> {
        let signature = &self.signatures[&index];
        {
            let mut handlers = FxHashSet::default();
            for handler in call
                .children
                .iter()
                .filter(|node| node.tag == "on" && !node.flag("@pack-event"))
            {
                let name = handler.name()?;
                if !signature.events.contains(name) {
                    return fail(handler.span, format!("unknown template event `{name}`"));
                }
                if !handlers.insert(name) {
                    return fail(
                        handler.span,
                        format!("duplicate template event handler `{name}`"),
                    );
                }
            }
        }
        if call
            .entries
            .iter()
            .any(|entry| crate::schema::context_slot_key(entry.field()).is_some())
        {
            let scope = PartScope::default();
            let bounds = self.root_bounds(
                &self.source.declarations[index].children,
                PartScope::callee(call, &scope),
            )?;
            call.span.ensure(
                bounds == (1, 1),
                "command-context requires exactly one concrete root",
            )?;
        }
        if let Some(request) = call.prop(crate::motion::FOCUS_REQUEST) {
            let scope = PartScope::default();
            let bounds = self.root_bounds(
                &self.source.declarations[index].children,
                PartScope::callee(call, &scope),
            )?;
            request.span.ensure(
                bounds == (1, 1),
                "focus request requires exactly one concrete root",
            )?;
        }
        if call
            .children
            .iter()
            .filter_map(|block| self.module.attached_styles.get(block.span))
            .any(|rule| rule.targets_root())
        {
            let scope = PartScope::default();
            let bounds = self.root_bounds(
                &self.source.declarations[index].children,
                PartScope::callee(call, &scope),
            )?;
            call.span.ensure(
                bounds == (1, 1),
                "instance style requires exactly one concrete root",
            )?;
        }
        if !forwards_rest(call) {
            for parameter in &signature.required {
                let name = parameter.name()?;
                let supplied = call
                    .entries
                    .iter()
                    .filter_map(use_argument)
                    .any(|arg| parameter_name(arg) == name);
                if !supplied {
                    return fail(call.span, format!("missing required argument `{name}`"));
                }
            }
        }
        if !signature.slots.contains("default")
            && let Some(child) = call
                .children
                .iter()
                .find(|node| projected_content(node) && !node.slot_input() && node.tag != "@root")
        {
            return fail(child.span, "template does not declare a default slot");
        }
        let mut passed = FxHashSet::default();
        for slot in call.children.iter().filter(|node| node.slot_input()) {
            let name = slot.name()?;
            if !signature.slots.contains(name) {
                if name == "default"
                    && slot.arg(0).is_some_and(|entry| {
                        entry.annotation.as_deref() == Some("@empty-call-body")
                    })
                {
                    continue;
                }
                return fail(slot.span, format!("unknown slot `{name}`"));
            }
            if !passed.insert(name) {
                return fail(slot.span, format!("duplicate slot `{name}`"));
            }
        }

        Ok(())
    }

    fn root_bounds(&self, nodes: &[Node], scope: PartScope<'_>) -> Parsed<(u8, u8)> {
        self.roots_with(nodes, scope, &mut |_| Ok(()))
    }

    fn roots_with<'n>(
        &self,
        nodes: &'n [Node],
        scope: PartScope<'n>,
        check: &mut impl FnMut(&Node) -> Parsed<()>,
    ) -> Parsed<(u8, u8)>
    where
        'a: 'n,
    {
        self.topology_bounds(
            nodes,
            scope,
            &mut |node, scope| match node.tag.as_str() {
                "use" => {
                    check(node)?;
                    Ok(BoundLeaf::Block(
                        &self.source.declarations[self.callee(node)?].children,
                        PartScope::callee(node, scope),
                    ))
                }
                "slot" if !node.flag("@slot-anchor") => Ok(match scope.project(node)? {
                    Some((children, scope)) => BoundLeaf::Block(children, scope),
                    None => BoundLeaf::Value((0, 2)),
                }),
                _ => {
                    check(node)?;
                    Ok(BoundLeaf::Value((1, 1)))
                }
            },
            false,
        )
    }

    fn topology_bounds<'n>(
        &self,
        nodes: &'n [Node],
        scope: PartScope<'n>,
        leaf: &mut impl FnMut(&'n Node, &PartScope<'n>) -> Parsed<BoundLeaf<'n>>,
        descend: bool,
    ) -> Parsed<(u8, u8)> {
        use BoundStep::*;
        let add = |left: (u8, u8), right: (u8, u8)| {
            ((left.0 + right.0).min(2), (left.1 + right.1).min(2))
        };
        let union = |left: (u8, u8), right: (u8, u8)| (left.0.min(right.0), left.1.max(right.1));
        let mut work = vec![Block(BoundBlock::new(nodes, scope))];
        let mut values = Vec::new();
        while let Some(step) = work.pop() {
            match step {
                Block(mut block) => {
                    let Some(node) = block.next() else {
                        values.push(block.total);
                        continue;
                    };
                    let scope = block.scope.clone();
                    match node.tag.as_str() {
                        "if" => {
                            let mut alternatives = Vec::new();
                            let mut fallthrough = true;
                            let mut arm = node;
                            loop {
                                let condition = if arm.tag == "else" {
                                    Some(true)
                                } else {
                                    arm.arg(0).and_then(|entry| self.condition(entry, &scope))
                                };
                                if fallthrough && condition != Some(false) {
                                    alternatives.push(arm.children.as_slice());
                                }
                                fallthrough &= condition != Some(true);
                                let Some(next) = block.next_branch() else {
                                    break;
                                };
                                arm = next;
                            }
                            work.push(Resume(block, node));
                            work.push(Union(alternatives.len(), fallthrough));
                            work.extend(
                                alternatives
                                    .into_iter()
                                    .rev()
                                    .map(|nodes| Block(BoundBlock::new(nodes, scope.flow()))),
                            );
                        }
                        "match" => {
                            let selected = self.selected_match_arm(node, &scope);
                            let arms = match_arms(node)
                                .filter(|arm| {
                                    selected.is_none_or(|selected| std::ptr::eq(*arm, selected))
                                })
                                .collect::<Vec<_>>();
                            work.push(Resume(block, node));
                            work.push(Union(arms.len(), false));
                            work.extend(
                                arms.into_iter()
                                    .rev()
                                    .map(|arm| Block(BoundBlock::new(&arm.children, scope.flow()))),
                            );
                        }
                        "for" | "virtual-for" => {
                            work.push(Resume(block, node));
                            work.push(Repeat);
                            work.push(Block(BoundBlock::new(&node.children, scope.flow())));
                        }
                        _ => {
                            work.push(Resume(block, node));
                            match leaf(node, &scope)? {
                                BoundLeaf::Block(nodes, scope) => {
                                    work.push(Block(BoundBlock::new(nodes, scope)));
                                }
                                BoundLeaf::Value(value) if descend && node.tag != "use" => {
                                    work.push(Add(value));
                                    work.push(Block(BoundBlock::new(
                                        &node.children,
                                        scope.children(),
                                    )));
                                }
                                BoundLeaf::Value(value) => values.push(value),
                            }
                        }
                    }
                }
                Resume(mut block, node) => {
                    let bound = values.pop().expect("completed topology node");
                    let bound = match node
                        .prop("when")
                        .map(|entry| self.condition(entry, &block.scope))
                    {
                        Some(Some(false)) => (0, 0),
                        Some(None) => (0, bound.1),
                        _ => bound,
                    };
                    block.total = add(block.total, bound);
                    work.push(Block(block));
                }
                Union(count, fallthrough) => {
                    let start = values.len() - count;
                    let mut alternatives = values.drain(start..);
                    let bound = alternatives
                        .next()
                        .map_or((0, 0), |first| alternatives.fold(first, union));
                    values.push(if fallthrough {
                        union(bound, (0, 0))
                    } else {
                        bound
                    });
                }
                Repeat => {
                    let (_, max) = values.pop().expect("completed topology loop");
                    values.push((0, if max == 0 { 0 } else { 2 }));
                }
                Add(value) => {
                    let children = values.pop().expect("completed topology children");
                    values.push(add(value, children));
                }
            }
        }
        Ok(values.pop().expect("completed topology block"))
    }

    fn check_pack(&self, call: &'a Node, index: usize, locals: &Locals<'a>) -> Parsed<()> {
        let entries: SmallVec<[_; 4]> = call.entries.iter().filter(|entry| pack(entry)).collect();
        let pack_events = call
            .children
            .iter()
            .filter(|node| node.flag("@pack-event"))
            .collect::<Vec<_>>();
        if entries.is_empty() && pack_events.is_empty() && !forwards_rest(call) {
            return Ok(());
        }
        let mut pending = vec![(index, pack_events, crate::schema::StyleGroup::ALL.to_vec())];
        let mut seen = FxHashSet::default();
        while let Some((index, events, allowed_groups)) = pending.pop() {
            if !seen.insert((
                index,
                events.iter().map(|node| node.span).collect::<Vec<_>>(),
                allowed_groups.clone(),
            )) {
                continue;
            }
            let template = &self.source.declarations[index];
            let groups = template
                .text("@props-pack")
                .unwrap_or_default()
                .split(',')
                .filter_map(crate::schema::StyleGroup::named)
                .filter(|group| allowed_groups.contains(group))
                .collect::<Vec<_>>();
            call.span.ensure(
                template.prop("@props-pack").is_some(),
                "template does not admit a Props pack",
            )?;
            for node in &self.signatures[&index].rest {
                let mut inherited = events.clone();
                for handler in node.children.iter().filter(|node| node.tag == "on") {
                    let name = handler.name()?;
                    handler.span.ensure(
                        !events.iter().any(|event| event.name().ok() == Some(name)),
                        "duplicate event writer in Props forwarding",
                    )?;
                    if handler.flag("@pack-event") {
                        inherited.push(handler);
                    }
                }
                if node.tag == "use" {
                    pending.push((self.callee(node)?, inherited, groups.clone()));
                    continue;
                }
                let mut provided = FxHashSet::default();
                for entry in &entries {
                    let field = parameter_name(entry.field());
                    let canonical = canonical_property(&node.tag, field);
                    entry.span.ensure(
                        provided.insert(canonical),
                        "duplicate canonical Props declaration",
                    )?;
                    entry.span.ensure(
                        canonical != "display" || entry.as_str() != Some("contents"),
                        "display: contents must be authored on the grouping node",
                    )?;
                    let mode = match entry.value {
                        PropExpr::Literal(_) => crate::schema::BindingMode::Fixed,
                        _ => crate::schema::BindingMode::Read,
                    };
                    entry.span.ensure(
                        groups.iter().any(|group| {
                            crate::schema::forward_property_mode(
                                &node.tag,
                                field,
                                group.id(),
                                mode,
                                self.module.custom_tags(),
                            )
                        }),
                        "property is outside the receiver's Props grants",
                    )?;
                    if let Some(kind) =
                        property_kind(&node.tag, canonical, self.module.custom_tags())
                    {
                        self.check_property(&node.tag, canonical, kind, entry, locals)?;
                    } else {
                        return fail(entry.span, format!("unknown Props property `{field}`"));
                    }
                }
            }
        }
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
            .any(|spec| spec.matches_name(tag))
        {
            return fail(node.span, format!("unknown element `{tag}`"));
        }
        let contents = node.prop("display").and_then(Entry::as_str) == Some("contents");
        if contents {
            node.span.ensure(
                tag == "box" && !node.children.iter().any(|child| child.tag == "on"),
                "display: contents requires a non-interactive grouping box",
            )?;
        }
        for entry in &*node.entries {
            if contents
                && !matches!(
                    entry.field(),
                    "display" | "id" | "key" | "class" | "flex-direction"
                )
                && !super::expand::node_metadata(entry.field())
            {
                entry.span.ensure(
                    crate::schema::resolve_property_effects(
                        tag,
                        entry.field(),
                        self.module.custom_tags(),
                    )
                    .is_none_or(|effects| {
                        effects.iter().all(|effect| {
                            matches!(
                                effect,
                                crate::schema::PropertyEffect::Identity
                                    | crate::schema::PropertyEffect::Match
                            )
                        })
                    }),
                    "property requires a layout or interaction box",
                )?;
            }
            if entry.field() == "@focus-unavailable"
                || super::configuration::focus_link(entry.field())
                    && matches!(&entry.value, PropExpr::Literal(UiValue::Object(reference)) if reference.contains_key("@node-ref"))
            {
                continue;
            }
            if is_rest_marker(entry) || super::expand::node_metadata(entry.field()) {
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
        if let Some(spec) = self.module.custom_tag(tag) {
            if let Some(coercion) = spec.property_coercion(name) {
                if let Some(value) = constant(self.module, entry) {
                    entry.span.ensure(coercion.conversion.convert(&value).is_some(), "invalid property value for declared unit conversion (expected nonnegative logical pixels or milliseconds)")?;
                } else if let Some(actual) = self.entry_kind(entry, locals) {
                    entry.span.ensure(
                        match coercion.conversion {
                            crate::schema::PropertyCoercion::DurationToMs => {
                                matches!(actual, ValueKind::I64 | ValueKind::F64)
                            }
                            crate::schema::PropertyCoercion::LengthPxToF64 => matches!(
                                actual,
                                ValueKind::Length | ValueKind::I64 | ValueKind::F64
                            ),
                        },
                        "invalid property type for declared unit conversion",
                    )?;
                }
                entry.span.ensure(
                    !entry.field().starts_with("bind:"),
                    "converted property is read-only",
                )?;
                return Ok(());
            }
            if spec.is_row_key_property(name) {
                if let Some(kind) = self.entry_kind(entry, locals) {
                    entry.span.ensure(
                        matches!(
                            kind,
                            ValueKind::Str | ValueKind::I64 | ValueKind::U64 | ValueKind::Null
                        ),
                        "property requires a RowKey",
                    )?;
                }
                return Ok(());
            }
        }
        if let Some(value) = constant(self.module, entry) {
            if (tag, name) == ("render-slot", "id") {
                return super::style::validate_render_slot_id(&value, entry.span);
            }
            if !valid_property_value(name, kind, &value) {
                let message = if name == "line-height" {
                    if matches!(value, UiValue::Length(fret_core::layout::Length::Rem(_))) {
                        format!(
                            "invalid value for {} (`rem` is not supported for `line-height`; use pixel lengths, \"normal\", or a relative multiplier such as \"1.4x\")",
                            subject()
                        )
                    } else {
                        format!(
                            "invalid value for {} (expected pixel length, \"normal\", or \"<ratio>x\" multiplier)",
                            subject()
                        )
                    }
                } else {
                    format!("invalid value for {} (expected {kind:?})", subject())
                };
                return fail(entry.span, message);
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
        let parameter = parameter_name(name);
        let Some(expected) = self.signatures[&index].params.get(parameter) else {
            return fail(entry.span, format!("unknown argument `{name}`"));
        };
        if let Some(expected) = expected {
            self.check_type(entry, locals, *expected, true, || {
                format!("argument `{name}`")
            })?;
        }
        Ok(())
    }

    fn record_write_use(
        &mut self,
        node: &Node,
        entry: &Entry,
        locals: &Locals<'a>,
        consumer: WriteConsumer<'a>,
    ) {
        let Some(expr) = self.module.expression(entry) else {
            return;
        };
        let parameter = |access: PathAccess<PathId>| {
            let (name, declaration) = self
                .parameters
                .get_key_value(self.module.symbols.resolve(access.base)?)?;
            (locals.iter().rposition(|(local, _)| local == name) == Some(declaration.0))
                .then_some((*name, declaration.1))
        };
        let direct = expr.path_access();
        let mut targets = SmallVec::<[PathAccess<PathId>; 2]>::new();
        if entry.field().starts_with("bind:") {
            targets.extend(direct);
        } else if entry
            .annotation
            .as_deref()
            .is_some_and(|annotation| annotation.starts_with("@forward:"))
        {
            for (index, (head, suffix)) in expr.coalesce_spine().enumerate() {
                let terminal_alternate = index != 0 && suffix.is_none();
                let Some(access) = head
                    .path_access()
                    .filter(|access| access.channel.is_none() || terminal_alternate)
                else {
                    break;
                };
                if let Some((_, declaration)) = parameter(access) {
                    if declaration.flag("inout") {
                        targets.push(access);
                    }
                    if declaration.flag("required") {
                        break;
                    }
                } else {
                    if terminal_alternate
                        && let Some(name) = self.module.symbols.resolve(access.base)
                    {
                        let head = path_head(name);
                        let local_state = match locals.iter().rposition(|(local, _)| *local == head)
                        {
                            Some(index) => self.local_states.get(head) == Some(&index),
                            None => self
                                .source
                                .local_name(entry.span.file_id, name, |name| {
                                    self.states.contains_key(name)
                                })
                                .is_some(),
                        };
                        if local_state {
                            targets.push(access);
                        }
                    }
                    break;
                }
            }
        } else if forwards_rest(node)
            && let Some(access) = direct
            && let Some((name, declaration)) = parameter(access)
            && name == parameter_name(entry.field())
            && declaration.flag("inout")
        {
            targets.push(access);
        }
        for access in targets {
            let target = if access.channel.is_some() {
                Some(DeclaredType {
                    name: "vector channel",
                    kind: ValueKind::F64,
                    row: None,
                    nullable: false,
                })
            } else {
                self.module
                    .symbols
                    .resolve(access.base)
                    .and_then(|name| self.path_type(locals, entry.span.file_id, name))
            };
            self.write_uses.push(WriteUse {
                consumer,
                target,
                parameter: access
                    .channel
                    .is_none()
                    .then(|| parameter(access))
                    .flatten()
                    .map(|(name, _)| (self.active_template, name)),
                span: entry.span,
            });
        }
    }

    fn check_write_domains(&self) -> Parsed<()> {
        let mut callers = FxHashMap::<_, SmallVec<[&WriteUse<'_>; 2]>>::default();
        let mut work = Vec::new();
        for write in &self.write_uses {
            match write.consumer {
                WriteConsumer::Port(domain) => work.push((write, domain)),
                WriteConsumer::Parameter(parameter) => {
                    callers.entry(parameter).or_default().push(write)
                }
            }
        }
        let mut checked = FxHashSet::default();
        while let Some((write, domain)) = work.pop() {
            if let Some(target) = write.target {
                domain.check(target, write.span)?;
            }
            if let Some(parameter) = write.parameter
                && checked.insert((parameter, domain))
                && let Some(callers) = callers.get(&parameter)
            {
                work.extend(callers.iter().map(|&caller| (caller, domain)));
            }
        }
        Ok(())
    }

    fn call_locals(&self, index: usize, call: &'a Node, caller: &Locals<'a>) -> Parsed<Locals<'a>> {
        let signature = &self.signatures[&index];
        let implicit = false;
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
        for state in declarations
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "state" | "computed" | "out" | "consume"))
        {
            locals.push((
                state.text("as").unwrap_or(state.name()?),
                DeclaredType::read(state)?,
            ));
        }
        Ok(locals)
    }

    fn inferred_type(&self, entry: &Entry, locals: &Locals<'a>) -> Option<DeclaredType<'a>> {
        if let Some(access) = self
            .module
            .expression(entry)
            .and_then(CompiledExpr::path_access)
            && access.channel.is_none()
            && let Some(path) = self.module.symbols.resolve(access.base)
            && let Some(known) = self.path_type(locals, entry.span.file_id, path)
        {
            return Some(known);
        }
        self.entry_kind(entry, locals).map(|kind| DeclaredType {
            name: kind_name(kind),
            kind,
            row: None,
            nullable: false,
        })
    }

    fn slot_exports(&self, slot: &'a Node, locals: &Locals<'a>) -> Locals<'a> {
        let mut exports = Locals::new();
        for entry in slot_arguments(slot) {
            if let Some(name) = use_argument(entry) {
                exports.retain(|(earlier, _)| *earlier != name);
                exports.push((name, self.inferred_type(entry, locals)));
            }
        }
        exports
    }

    fn projected_bindings(
        &self,
        slot: Option<&'a Node>,
        exports: &[Local<'a>],
    ) -> Parsed<Locals<'a>> {
        let Some(slot) = slot else {
            return Ok(SmallVec::from_slice(exports));
        };
        for entry in slot.entries.iter() {
            if let Some(name) = entry.field().strip_prefix("@slot-import:")
                && !exports.iter().any(|(export, _)| *export == name)
            {
                return fail(
                    entry.span,
                    format!("unknown export `{name}` on slot `{}`", slot.name()?),
                );
            }
        }
        let mut aliases = FxHashSet::default();
        exports
            .iter()
            .map(|(name, kind)| {
                let alias = super::expand::slot_alias(Some(slot), name);
                if !aliases.insert(alias) {
                    return fail(slot.span, format!("duplicate slot binding `{alias}`"));
                }
                Ok((alias, *kind))
            })
            .collect()
    }

    fn call_slot_exports(
        &self,
        index: usize,
        call: &'a Node,
        caller: &Locals<'a>,
        scope: &PartScope<'a>,
    ) -> Parsed<SlotExports<'a>> {
        use ExportStep::*;
        if call.children.is_empty() {
            return Ok(FxHashMap::default());
        }
        let mut contexts = vec![ExportContext {
            locals: self.call_locals(index, call, caller)?,
            exports: FxHashMap::default(),
        }];
        let mut work = vec![Block(ExportBlock::new(
            &self.source.declarations[index].children,
            PartScope::callee(call, scope),
            0,
        ))];
        while let Some(step) = work.pop() {
            match step {
                Block(mut block) => {
                    let context = contexts.last_mut().expect("active slot export call");
                    let Some(node) = block.nodes.next() else {
                        context.locals.truncate(block.restore);
                        continue;
                    };
                    let scope = block.scope.clone();
                    if node.tag == "let" {
                        self.bind_let(node, &mut context.locals)?;
                        work.push(Block(block));
                        continue;
                    }
                    let visible =
                        !scope.skips(node) && self.visible_branch(node, &scope, &mut block.taken);
                    work.push(Block(block));
                    if !visible {
                        continue;
                    }
                    let count = context.locals.len();
                    match node.tag.as_str() {
                        "use" => {
                            if has_slot_projections(&node.children, true) {
                                let index = self.callee(node)?;
                                let locals = self.call_locals(index, node, &context.locals)?;
                                work.push(ReturnCall(node, scope.clone()));
                                contexts.push(ExportContext {
                                    locals,
                                    exports: FxHashMap::default(),
                                });
                                work.push(Block(ExportBlock::new(
                                    &self.source.declarations[index].children,
                                    PartScope::callee(node, &scope),
                                    0,
                                )));
                            }
                            continue;
                        }
                        "for" => add_loop_locals(&mut context.locals, node)?,
                        "match-arm" => self.add_pattern_locals(node, &mut context.locals),
                        "slot" => {
                            let bindings = self.slot_exports(node, &context.locals);
                            let name = node.name()?;
                            if scope
                                .call
                                .as_deref()
                                .is_some_and(|call| slot_content(call.node, name).is_some())
                            {
                                context
                                    .exports
                                    .entry(name)
                                    .and_modify(|previous| merge_slot_types(previous, &bindings))
                                    .or_insert(bindings);
                                continue;
                            }
                            context.locals.extend(bindings.iter().copied());
                        }
                        _ => {}
                    }
                    work.push(Block(ExportBlock::new(
                        &node.children,
                        scope.children(),
                        count,
                    )));
                }
                ReturnCall(call, scope) => {
                    let exports = contexts.pop().expect("completed slot export call").exports;
                    let projections = exports
                        .into_iter()
                        .filter_map(|(name, bindings)| {
                            let (nodes, owner) =
                                super::expand::projected_slot(&call.children, name)?;
                            Some(Projection(
                                nodes,
                                owner,
                                scope.clone(),
                                bindings.into_boxed_slice(),
                            ))
                        })
                        .collect::<Vec<_>>();
                    work.extend(projections.into_iter().rev());
                }
                Projection(nodes, owner, mut scope, bindings) => {
                    let context = contexts.last_mut().expect("slot projection caller");
                    let count = context.locals.len();
                    context
                        .locals
                        .extend(self.projected_bindings(owner, &bindings)?);
                    scope.skip_named_slots = owner.is_none();
                    work.push(Block(ExportBlock::new(nodes, scope, count)));
                }
            }
        }
        Ok(contexts.pop().expect("completed slot exports").exports)
    }

    fn validate_write(
        &self,
        node: &Node,
        locals: &[(&str, Option<DeclaredType<'a>>)],
    ) -> Parsed<()> {
        let target = super::events::target(node)?;
        self.check_loop_accesses(&target, locals)?;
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
                && !matches!(actual, ValueKind::I64 | ValueKind::U64 | ValueKind::F64)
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
            let kind = (*kind)?;
            if head == path {
                return Some(kind);
            }
            return loop_path_kind(kind.row?, kind.kind, &path[head.len() + 1..]).map(|kind| {
                DeclaredType {
                    name: kind_name(kind),
                    kind,
                    row: None,
                    nullable: false,
                }
            });
        }
        if let Some(local) = self
            .source
            .local_name(file, path, |name| self.states.contains_key(name))
        {
            return self.states[local.as_ref()];
        }
        self.module.externs.get(path).and_then(|(external, _)| {
            let row_key = external.linked.as_ref().is_some_and(|ty| ty.is_row_key());
            (external.kind != ValueKind::Null || row_key).then_some(DeclaredType {
                name: if row_key {
                    "RowKey"
                } else {
                    kind_name(external.kind)
                },
                kind: external.kind,
                row: None,
                nullable: external.nullable,
            })
        })
    }

    fn check_loop_accesses(
        &self,
        entry: &Entry,
        locals: &[(&str, Option<DeclaredType<'a>>)],
    ) -> Parsed<bool> {
        let Some(expr) = self.module.expression(entry) else {
            return Ok(false);
        };
        let mut reads_row = false;
        for access in expr.path_accesses() {
            let Some(name) = self.module.symbols.resolve(access.base) else {
                continue;
            };
            let head = path_head(name);
            let Some((_, Some(declared))) = locals.iter().rfind(|(name, _)| *name == head) else {
                continue;
            };
            let Some(node) = declared.row else { continue };
            reads_row = true;
            if head == name {
                continue;
            }
            let fields = node
                .entries
                .iter()
                .any(|entry| entry.field().starts_with("field:"));
            let kind = |path| {
                self.path_type(locals, entry.span.file_id, path)
                    .map(|value| value.kind)
            };
            if kind(name).is_none()
                && (fields || declared.kind != ValueKind::Object)
                && !PathAccess::resolve(name, kind).is_ok_and(|access| access.channel.is_some())
            {
                return fail(
                    entry.span,
                    format!(
                        "unknown field `{}` on loop item `{head}`",
                        &name[head.len() + 1..]
                    ),
                );
            }
        }
        Ok(reads_row)
    }

    fn entry_kind(
        &self,
        entry: &Entry,
        locals: &[(&str, Option<DeclaredType<'a>>)],
    ) -> Option<ValueKind> {
        if let Some(value) = constant(self.module, entry) {
            return Some(crate::expr::value_kind(&value));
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
            && !(expected.name.trim_end_matches('?') == "RowKey"
                && matches!(actual, ValueKind::I64 | ValueKind::U64 | ValueKind::Str))
            && !(actual == ValueKind::Null && (expected.name == "action" || expected.nullable))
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
        if !spec.control_metadata().keyed_parts.is_empty() {
            let mut keys = PartKeys::new(spec);
            self.static_part_keys(&node.children, &scope, &mut keys)?;
            keys.finish(node.span)?;
        }
        for part in spec.parts().iter().filter(|part| constrained(part)) {
            let query = PartQuery {
                owner: spec.tag,
                name: part.name,
                placement: part.placement,
                limit: part.min_count.max(1),
                guaranteed: false,
            };
            let count =
                self.possible_parts(&node.children, &scope, PartParent::default(), query)?;
            if count < part.min_count {
                if part.role == crate::schema::PartRole::Decorator {
                    continue;
                }
                if let Some(name) = part.required_when
                    && self.possible_parts(
                        &node.children,
                        &scope,
                        PartParent::default(),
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
                return missing_part(spec.tag, node.span, part, count);
            }
            if let Some(maximum) = part.max_count {
                let count = self.possible_parts(
                    &node.children,
                    &scope,
                    PartParent::default(),
                    PartQuery {
                        guaranteed: true,
                        limit: maximum.saturating_add(1),
                        ..query
                    },
                )?;
                if count > maximum {
                    return Err(ControlAttachError {
                        tag: spec.tag,
                        part: part.name,
                        span: node.span,
                        kind: ControlAttachErrorKind::Duplicate {
                            maximum,
                            actual: count,
                        },
                    }
                    .into());
                }
            }
        }
        Ok(())
    }

    fn static_part_keys<'n>(
        &self,
        nodes: &'n [Node],
        scope: &PartScope<'n>,
        keys: &mut PartKeys,
    ) -> Parsed<()> {
        let mut work = vec![(nodes.iter(), scope.clone())];
        while let Some((siblings, scope)) = work.last_mut() {
            let Some(node) = siblings.find(|node| !scope.skips(node)) else {
                work.pop();
                continue;
            };
            if is_flow(&node.tag)
                || node.prop("when").is_some()
                || node.entries.iter().any(is_rest_marker)
            {
                keys.complete = false;
                continue;
            }
            match self.static_part(node, scope) {
                Some(UiValue::Str(part)) => {
                    let item_key = node.prop("item-key");
                    let key = item_key.map_or_else(|| node.key(), Entry::as_str);
                    keys.observe(&part, key, item_key.is_none().then_some(""), node.span)?;
                }
                None => keys.complete = false,
                _ => {}
            }
            if part_boundary(self.module, &node.tag).is_none() && !node.children.is_empty() {
                let children = scope.children();
                work.push((node.children.iter(), children));
            }
        }
        Ok(())
    }

    fn validate_part_call<'n>(
        &mut self,
        index: usize,
        call: &'n Node,
        caller: &PartScope<'n>,
    ) -> Parsed<()>
    where
        'a: 'n,
    {
        if !self.module.custom_tags.iter().any(has_part_constraints)
            || call.children.is_empty() && !self.empty_part_calls.insert(index)
        {
            return Ok(());
        }
        let scope = PartScope::callee(call, caller);
        let mut work = vec![(
            self.source.declarations[index].children.iter(),
            scope,
            false,
        )];
        while let Some((siblings, scope, taken)) = work.last_mut() {
            let Some(node) =
                siblings.find(|node| !scope.skips(node) && self.visible_branch(node, scope, taken))
            else {
                work.pop();
                continue;
            };
            let (children, child_scope) = match node.tag.as_str() {
                "use" => {
                    let index = self.callee(node)?;
                    if node.children.is_empty() && !self.empty_part_calls.insert(index) {
                        continue;
                    }
                    (
                        self.source.declarations[index].children.as_slice(),
                        PartScope::callee(node, scope),
                    )
                }
                "slot" => {
                    let Some(projection) = scope.project(node)? else {
                        continue;
                    };
                    projection
                }
                "for" | "if" | "else-if" | "else" | "match" | "match-arm" => {
                    (&node.children[..], scope.flow())
                }
                _ => {
                    self.validate_static_parts(node, scope)?;
                    (&node.children[..], scope.children())
                }
            };
            if !children.is_empty() {
                work.push((children.iter(), child_scope, false));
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
    fn possible_parts<'n>(
        &mut self,
        nodes: &'n [Node],
        scope: &PartScope<'n>,
        parent: PartParent,
        query: PartQuery,
    ) -> Parsed<usize>
    where
        'a: 'n,
    {
        use PartStep::*;
        let mut work = vec![Block(PartBlock::new(nodes, scope.clone(), parent))];
        let mut values = Vec::<usize>::new();
        while let Some(step) = work.pop() {
            match step {
                Block(mut block) => {
                    let total = block.count.saturating_add(block.branch_max);
                    if query.placement == PartPlacement::Descendant && total >= query.limit {
                        values.push(query.limit);
                        continue;
                    }
                    let mut active = None;
                    for node in block.nodes.by_ref() {
                        if block.scope.skips(node) {
                            continue;
                        }
                        let tag = node.tag.as_str();
                        if query.guaranteed
                            && (matches!(tag, "if" | "else-if" | "else" | "for")
                                || node.prop("when").is_some_and(|entry| {
                                    self.condition(entry, &block.scope) != Some(true)
                                }))
                        {
                            continue;
                        }
                        if !matches!(tag, "else-if" | "else") {
                            block.count = block.count.saturating_add(block.branch_max);
                            block.branch_max = 0;
                        }
                        if self.visible_branch(node, &block.scope, &mut block.taken) {
                            active = Some(node);
                            break;
                        }
                    }
                    let Some(node) = active else {
                        values.push(
                            block
                                .count
                                .saturating_add(block.branch_max)
                                .min(query.limit),
                        );
                        continue;
                    };
                    let scope = block.scope.clone();
                    let parent = block.parent;
                    let branch = matches!(node.tag.as_str(), "if" | "else-if" | "else");
                    work.push(Resume(block, branch));
                    match node.tag.as_str() {
                        "slot" => {
                            if node.flag("@slot-anchor") && node.text("part") == Some(query.name) {
                                values.push(usize::from(parent.allows(query.placement)));
                            } else if let Some((children, scope)) = scope.project(node)? {
                                work.push(Block(PartBlock::new(children, scope, parent)));
                            } else {
                                values.push(
                                    if !query.guaranteed && parent.allows(query.placement) {
                                        query.limit
                                    } else {
                                        0
                                    },
                                );
                            }
                        }
                        "use" => {
                            let index = self.callee(node)?;
                            let key = node.children.is_empty().then_some((
                                index,
                                query,
                                parent.depth == 0,
                                parent.allows(query.placement),
                            ));
                            if let Some(count) =
                                key.and_then(|key| self.template_parts.get(&key).copied())
                            {
                                values.push(count);
                            } else {
                                if let Some(key) = key {
                                    work.push(Cache(key));
                                }
                                work.push(Block(PartBlock::new(
                                    &self.source.declarations[index].children,
                                    PartScope::callee(node, &scope),
                                    parent,
                                )));
                            }
                        }
                        "for" => {
                            work.push(Repeat);
                            work.push(Block(PartBlock::new(&node.children, scope.flow(), parent)));
                        }
                        "if" | "else-if" | "else" => {
                            work.push(Block(PartBlock::new(&node.children, scope.flow(), parent)));
                        }
                        "match" => {
                            if let Some(arm) = self.selected_match_arm(node, &scope) {
                                work.push(Block(PartBlock::new(
                                    &arm.children,
                                    scope.flow(),
                                    parent,
                                )));
                            } else {
                                let arms = match_arms(node).collect::<Vec<_>>();
                                work.push(Match(arms.len()));
                                work.extend(arms.into_iter().rev().map(|arm| {
                                    Block(PartBlock::new(&arm.children, scope.flow(), parent))
                                }));
                            }
                        }
                        _ => {
                            let value = self.static_part(node, &scope);
                            let name = value
                                .as_ref()
                                .map_or(PartName::Unknown, |value| PartName::Known(value.as_str()));
                            let allowed = parent.allows(query.placement);
                            if !allowed
                                && matches!(name, PartName::Known(Some(name)) if name == query.name)
                            {
                                return Err(misplaced_part(
                                    query.owner,
                                    node.span,
                                    query.name,
                                    query.placement,
                                ));
                            }
                            let count = usize::from(
                                allowed
                                    && match name {
                                        PartName::Unknown => !query.guaranteed,
                                        PartName::Known(name) => name == Some(query.name),
                                    },
                            );
                            if part_boundary(self.module, &node.tag).is_none()
                                && !node.children.is_empty()
                            {
                                work.push(Add(count));
                                work.push(Block(PartBlock::new(
                                    &node.children,
                                    scope.children(),
                                    parent.child(name, query.placement),
                                )));
                            } else {
                                values.push(count);
                            }
                        }
                    }
                }
                Resume(mut block, branch) => {
                    let count = values.pop().expect("completed part node");
                    if branch {
                        block.branch_max = block.branch_max.max(count);
                    } else {
                        block.count = block.count.saturating_add(count);
                    }
                    work.push(Block(block));
                }
                Cache(key) => {
                    self.template_parts
                        .insert(key, *values.last().expect("completed part call"));
                }
                Repeat => {
                    let count = values.pop().expect("completed part loop");
                    values.push(if count > 0 { query.limit } else { 0 });
                }
                Match(count) => {
                    let start = values.len() - count;
                    let arms = values.drain(start..);
                    let count = if query.guaranteed {
                        arms.min()
                    } else {
                        arms.max()
                    };
                    values.push(count.unwrap_or_default());
                }
                Add(count) => {
                    let children = values.pop().expect("completed part children");
                    values.push(count.saturating_add(children).min(query.limit));
                }
            }
        }
        Ok(values.pop().expect("completed part block"))
    }

    fn selected_match_arm<'n>(&self, node: &'n Node, scope: &PartScope<'_>) -> Option<&'n Node> {
        let tests = match_tests(node)
            .map(|entry| self.static_value(entry, scope))
            .collect::<Option<SmallVec<[UiValue; 8]>>>()?;
        match_arms(node).find(|arm| {
            self.module
                .type_tables
                .pattern(arm.span)
                .is_some_and(|pattern| pattern.select_product(&tests).is_some())
        })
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
        let Some(call) = scope.call.as_deref() else {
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
    guaranteed: bool,
}

#[derive(Clone, Default)]
struct PartScope<'a> {
    call: Option<Rc<PartCall<'a>>>,
    skip_named_slots: bool,
}

struct PartCall<'a> {
    node: &'a Node,
    caller: PartScope<'a>,
}

impl<'a> PartScope<'a> {
    fn callee(node: &'a Node, caller: &Self) -> Self {
        Self {
            call: Some(Rc::new(PartCall {
                node,
                caller: caller.clone(),
            })),
            skip_named_slots: false,
        }
    }

    fn children(&self) -> Self {
        self.flow()
    }

    fn flow(&self) -> Self {
        Self {
            skip_named_slots: false,
            ..self.clone()
        }
    }

    fn skips(&self, node: &Node) -> bool {
        !projected_content(node) || self.skip_named_slots && node.slot_input()
    }

    fn project(&self, node: &'a Node) -> Parsed<Option<(&'a [Node], Self)>> {
        let Some(call) = self.call.as_deref() else {
            return Ok(None);
        };
        Ok(Some(match slot_content(call.node, node.name()?) {
            Some((nodes, skip_named_slots)) => (
                nodes,
                Self {
                    skip_named_slots,
                    ..call.caller.clone()
                },
            ),
            None => (&node.children, self.flow()),
        }))
    }
}

struct ExportContext<'a> {
    locals: Locals<'a>,
    exports: SlotExports<'a>,
}

struct ExportBlock<'a> {
    nodes: std::slice::Iter<'a, Node>,
    scope: PartScope<'a>,
    restore: usize,
    taken: bool,
}

impl<'a> ExportBlock<'a> {
    fn new(nodes: &'a [Node], scope: PartScope<'a>, restore: usize) -> Self {
        Self {
            nodes: nodes.iter(),
            scope,
            restore,
            taken: false,
        }
    }
}

enum ExportStep<'a> {
    Block(ExportBlock<'a>),
    ReturnCall(&'a Node, PartScope<'a>),
    Projection(
        &'a [Node],
        Option<&'a Node>,
        PartScope<'a>,
        Box<[Local<'a>]>,
    ),
}

enum BoundLeaf<'a> {
    Value((u8, u8)),
    Block(&'a [Node], PartScope<'a>),
}

struct BoundBlock<'a> {
    remaining: &'a [Node],
    scope: PartScope<'a>,
    total: (u8, u8),
}

impl<'a> BoundBlock<'a> {
    fn new(remaining: &'a [Node], scope: PartScope<'a>) -> Self {
        Self {
            remaining,
            scope,
            total: (0, 0),
        }
    }

    fn next(&mut self) -> Option<&'a Node> {
        while let Some((node, rest)) = self.remaining.split_first() {
            self.remaining = rest;
            if !self.scope.skips(node) {
                return Some(node);
            }
        }
        None
    }

    fn next_branch(&mut self) -> Option<&'a Node> {
        let node = self.remaining.iter().find(|node| !self.scope.skips(node))?;
        matches!(node.tag.as_str(), "else-if" | "else")
            .then(|| self.next())
            .flatten()
    }
}

enum BoundStep<'a> {
    Block(BoundBlock<'a>),
    Resume(BoundBlock<'a>, &'a Node),
    Union(usize, bool),
    Repeat,
    Add((u8, u8)),
}

fn slot_content<'a>(call: &'a Node, name: &str) -> Option<(&'a [Node], bool)> {
    let (nodes, owner) = super::expand::projected_slot(&call.children, name)?;
    Some((nodes, owner.is_none()))
}

fn has_slot_projections(nodes: &[Node], named_arguments: bool) -> bool {
    let mut pending = vec![(nodes, named_arguments)];
    while let Some((nodes, named_arguments)) = pending.pop() {
        for node in nodes {
            if node.tag == "slot" && !(named_arguments && node.slot_input()) {
                return true;
            }
            if !node.children.is_empty() {
                pending.push((&node.children, node.tag == "use"));
            }
        }
    }
    false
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

pub(super) fn constant(module: &CompiledModule, entry: &Entry) -> Option<UiValue> {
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

fn enum_accepts_bool(name: &str) -> bool {
    matches!(name, "focus-mode" | "aria-current")
}

pub(super) fn valid_enum_value(name: &str, values: &[&str], value: &UiValue) -> bool {
    *value == UiValue::Null
        || enum_accepts_bool(name) && value.as_bool().is_some()
        || value.as_str().is_some_and(|value| values.contains(&value))
}

fn valid_property_kind(name: &str, expected: PropType, actual: ValueKind) -> bool {
    use PropType::*;
    use ValueKind as K;
    actual == K::Null
        || enum_accepts_bool(name) && actual == K::Bool
        || match expected {
            Any => true,
            Bool => actual == K::Bool,
            Text if name == "value" => true,
            Text if matches!(
                name,
                "grid-template-columns"
                    | "grid-template-rows"
                    | "grid-auto-columns"
                    | "grid-auto-rows"
            ) =>
            {
                matches!(actual, K::Str | K::List)
            }
            Text | Enum(_) => actual == K::Str,
            Color | Value(K::Color) => matches!(actual, K::Color | K::Str),
            Length | Value(K::Length) => matches!(actual, K::Length | K::I64 | K::F64 | K::Str),
            Scalar if crate::motion::authored_spatial_scalar(name).is_some() => {
                matches!(actual, K::I64 | K::F64 | K::Str)
                    || actual == K::Length
                        && matches!(name, "perspective" | "rotation" | "translate-z")
            }
            Scalar => {
                matches!(actual, K::Length | K::I64 | K::F64)
                    || actual == K::Str
                        && matches!(
                            name,
                            "animation-delay" | "font-width" | "radial-start-angle"
                        )
            }
            Asset => {
                matches!(actual, K::Str | K::Texture)
                    || name == "material" && matches!(actual, K::I64 | K::U64)
            }
            Value(kind) => kind == actual || matches!((kind, actual), (K::F64, K::I64)),
        }
}

fn valid_property_value(name: &str, expected: PropType, value: &UiValue) -> bool {
    use PropType::*;
    if crate::schema::grid_track_property("", name).is_some() {
        return crate::expr::encode_grid_tracks(value, usize::MAX)
            .is_ok_and(|value| super::style::valid_authored_value(name, &value));
    }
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
        Enum(values) => valid_enum_value(name, values, value),
        Color | Value(ValueKind::Color) => value.as_color().is_some(),
        Length if super::style::is_layout_length(name) => true,
        Length | Value(ValueKind::Length) if name != "line-height" => value.length().is_some(),
        _ => valid_property_kind(name, expected, crate::expr::value_kind(value)),
    }
}

fn kind_name(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Null => "null",
        ValueKind::Bool => "bool",
        ValueKind::I64 => "int",
        ValueKind::U64 => "u64",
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

fn missing_part(tag: &'static str, span: Span, part: &PartSpec, actual: usize) -> Parsed<()> {
    Err(ControlAttachError {
        tag,
        part: part.name,
        span,
        kind: ControlAttachErrorKind::Missing {
            minimum: part.min_count,
            actual,
        },
    }
    .into())
}

/// Hit, layout and selector inputs can govern a descendant's route even if that
/// descendant itself reads no private values.
pub(super) fn validate_effect_ownership(
    module: &CompiledModule,
    store: &crate::DataStore,
    roots: &[Desired],
    themes: &[SmolStr],
) -> Parsed<()> {
    use super::{PropertyValue, admission::PrivateTextGeometry};
    use crate::motion::Effect;

    #[derive(Default)]
    struct Ownership {
        effects: bool,
        geometry: Option<Span>,
        private: Option<Span>,
        contained: Option<Span>,
    }

    impl Ownership {
        fn reject_public_effect(&self) -> Parsed<()> {
            if self.effects
                && let Some(span) = self.private.or(self.geometry)
            {
                return fail(span, PRIVATE_GEOMETRY);
            }
            Ok(())
        }
    }

    struct Part<'a> {
        owner: Option<&'a Desired>,
        children: std::slice::Iter<'a, Desired>,
        ownership: Ownership,
    }

    let mut ancestors = SmallVec::<[_; 16]>::new();
    let mut pending = SmallVec::<[_; 8]>::new();
    pending.push(Part {
        owner: None,
        children: roots.iter(),
        ownership: Ownership::default(),
    });
    while let Some(part) = pending.last_mut() {
        if let Some(item) = part.children.next() {
            ancestors.push(item);
            pending.push(Part {
                owner: Some(item),
                children: item.children.iter(),
                ownership: Ownership::default(),
            });
            continue;
        }
        let part = pending.pop().expect("active part");
        let mut branch = part.ownership;
        branch.reject_public_effect()?;
        let Some(item) = part.owner else {
            break;
        };
        ancestors.pop();
        let node = &item.node;
        let properties = || node.props.iter().chain(&node.rules.props);
        let local_effect = item.handlers.is_some()
            || node.focus_request.is_some()
            || properties().any(|property| {
                matches!(
                    property.1,
                    PropertyValue::Declaration(_, Effect::Cue(_, Some(_)))
                ) || matches!(
                    &property.1,
                    PropertyValue::Declaration(_, Effect::Animation(_, Some(timeline)))
                        if timeline.has_markers()
                )
            });
        if local_effect && let Some(span) = branch.contained {
            // An ancestor's own route can still receive events from inside the box.
            return fail(span, PRIVATE_GEOMETRY);
        }
        branch.effects |= local_effect;
        let mut local_text = None;
        for property in properties() {
            if let Some(span) = private_geometry_input(module, store, node, property) {
                if property.0 == "value"
                    && !module.selector_attrs.contains("value")
                    && crate::schema::is_text_tag(&node.tag)
                    && !matches!(node.tag.as_str(), "button" | "rich_text")
                    && item.children.is_empty()
                {
                    local_text.get_or_insert(span);
                } else {
                    branch.private.get_or_insert(span);
                }
            }
        }
        branch.geometry = branch.geometry.or(local_text);
        branch.reject_public_effect()?;
        if let Some(span) = branch.geometry {
            match super::admission::private_text_geometry(
                module,
                item,
                &ancestors,
                themes,
                local_text.is_some(),
            ) {
                PrivateTextGeometry::Inline => {}
                PrivateTextGeometry::Contained => {
                    branch.contained.get_or_insert(span);
                    branch.geometry = None;
                }
                PrivateTextGeometry::Unproved => {
                    branch.private.get_or_insert(span);
                    branch.geometry = None;
                }
            }
        }
        let scope = &mut pending.last_mut().expect("parent part").ownership;
        scope.effects |= branch.effects;
        scope.geometry = scope.geometry.or(branch.geometry);
        scope.private = scope.private.or(branch.private);
        scope.contained = scope.contained.or(branch.contained);
    }
    Ok(())
}

pub(super) fn validate_live_effect_ownership(
    module: &CompiledModule,
    store: &crate::DataStore,
    tree: &UiTree,
    root: NodeId,
    nodes: &slotmap::SparseSecondaryMap<NodeId, MountedNode>,
) -> Parsed<()> {
    use super::PropertyValue;
    use crate::motion::Effect;

    #[derive(Default)]
    struct Ownership {
        effects: bool,
        private: Option<Span>,
    }

    struct Part<'a> {
        id: NodeId,
        children: std::slice::Iter<'a, NodeId>,
        ownership: Ownership,
    }

    let frame = |id| Part {
        id,
        children: tree.children(id).iter(),
        ownership: Ownership::default(),
    };
    let mut pending = SmallVec::<[_; 8]>::new();
    pending.push(frame(root));
    while let Some(part) = pending.last_mut() {
        if let Some(&child) = part.children.next() {
            pending.push(frame(child));
            continue;
        }
        let Part {
            id,
            ownership: mut scope,
            ..
        } = pending.pop().expect("active part");
        if let Some(node) = nodes.get(id) {
            let properties = || node.props.iter().chain(&node.rules.props);
            let local_effect = store.has_node_handlers(tree.id(), id)
                || node.focus_request.is_some()
                || properties().any(|property| {
                    matches!(
                        property.1,
                        PropertyValue::Declaration(_, Effect::Cue(_, Some(_)))
                    ) || matches!(
                        &property.1,
                        PropertyValue::Declaration(_, Effect::Animation(_, Some(timeline)))
                            if timeline.has_markers()
                    )
                });
            scope.effects |= local_effect;
            for property in properties() {
                if let Some(span) = private_geometry_input(module, store, node, property) {
                    let contained_leaf_text = property.0 == "value"
                        && !module.selector_attrs.contains("value")
                        && crate::schema::is_text_tag(&node.tag)
                        && !matches!(node.tag.as_str(), "button" | "rich_text")
                        && tree.children(id).is_empty()
                        && tree.style(id).is_some_and(|style| {
                            matches!(style.width, fret_core::layout::Length::Px(_))
                                && matches!(style.height, fret_core::layout::Length::Px(_))
                        });
                    if !contained_leaf_text {
                        scope.private.get_or_insert(span);
                    }
                }
            }
            if scope.effects
                && let Some(span) = scope.private
            {
                return fail(span, PRIVATE_GEOMETRY);
            }
        }
        if let Some(parent) = pending.last_mut() {
            parent.ownership.effects |= scope.effects;
            parent.ownership.private = parent.ownership.private.or(scope.private);
        }
    }
    Ok(())
}

const PRIVATE_GEOMETRY: &str =
    "secret expression controls observable layout, picking or selector state";

pub(super) fn has_private_geometry(
    module: &CompiledModule,
    store: &crate::DataStore,
    node: &MountedNode,
) -> bool {
    node.props
        .iter()
        .chain(&node.rules.props)
        .any(|property| private_geometry_input(module, store, node, property).is_some())
}

pub(super) fn validate_private_geometry<'a>(
    module: &CompiledModule,
    store: &crate::DataStore,
    node: &MountedNode,
    mut properties: impl Iterator<Item = &'a super::Property>,
) -> Parsed<()> {
    if let Some(span) =
        properties.find_map(|prop| private_geometry_input(module, store, node, prop))
    {
        return fail(span, PRIVATE_GEOMETRY);
    }
    Ok(())
}

fn private_geometry_input(
    module: &CompiledModule,
    store: &crate::DataStore,
    node: &MountedNode,
    super::Property(name, value, span): &super::Property,
) -> Option<Span> {
    let super::PropertyValue::Bound(binding) = value else {
        return None;
    };
    (binding
        .dependencies()
        .any(|path| store.is_diagnostic_redacted(path))
        && private_geometry_property(module, &node.tag, name))
    .then(|| span.unwrap_or(node.span))
}

pub(super) fn private_geometry_property(module: &CompiledModule, tag: &str, name: &str) -> bool {
    use crate::schema::PropertyEffect;

    module.selector_attrs.contains(name)
        || name.starts_with("class:")
        || name.starts_with("@fact:")
        || matches!(name, "@caller-class" | "part" | "secret" | "placeholder")
        || crate::schema::resolve_property_effects(tag, name, module.custom_tags()).is_some_and(
            |effects| {
                [
                    PropertyEffect::Hit,
                    PropertyEffect::Layout,
                    PropertyEffect::Match,
                ]
                .iter()
                .any(|effect| effects.contains(effect))
            },
        )
}

pub(super) fn validate_candidate_parts(module: &CompiledModule, roots: &[Desired]) -> Parsed<()> {
    if !module.attachments.is_empty() {
        super::attachments::validate_candidate(roots)?;
    }
    if module.custom_tags.iter().any(needs_part_validation) {
        validate_parts(module, roots)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum PartName<'a> {
    Known(Option<&'a str>),
    Unknown,
}

#[derive(Clone, Copy, Default)]
struct PartParent {
    depth: usize,
    matching_ancestor: bool,
}

impl PartParent {
    fn allows(self, placement: PartPlacement) -> bool {
        match placement {
            PartPlacement::Descendant => true,
            PartPlacement::DescendantOf(_) => self.matching_ancestor,
            PartPlacement::DirectChild => self.depth == 0,
            PartPlacement::DirectChildOrChildOf(_) => {
                self.depth == 0 || self.depth == 1 && self.matching_ancestor
            }
        }
    }

    fn child(self, name: PartName<'_>, placement: PartPlacement) -> Self {
        let matches = match placement {
            PartPlacement::DescendantOf(expected)
            | PartPlacement::DirectChildOrChildOf(expected) => {
                matches!(name, PartName::Unknown)
                    || matches!(name, PartName::Known(Some(name)) if name == expected)
            }
            _ => false,
        };
        Self {
            depth: self.depth + 1,
            matching_ancestor: self.matching_ancestor || matches,
        }
    }
}

type PartCacheKey = (usize, PartQuery, bool, bool);

struct PartBlock<'a> {
    nodes: std::slice::Iter<'a, Node>,
    scope: PartScope<'a>,
    parent: PartParent,
    count: usize,
    branch_max: usize,
    taken: bool,
}

impl<'a> PartBlock<'a> {
    fn new(nodes: &'a [Node], scope: PartScope<'a>, parent: PartParent) -> Self {
        Self {
            nodes: nodes.iter(),
            scope,
            parent,
            count: 0,
            branch_max: 0,
            taken: false,
        }
    }
}

enum PartStep<'a> {
    Block(PartBlock<'a>),
    Resume(PartBlock<'a>, bool),
    Cache(PartCacheKey),
    Repeat,
    Match(usize),
    Add(usize),
}

fn allows_part<'a>(
    placement: PartPlacement,
    direct: bool,
    parent_is_direct: bool,
    mut ancestors: impl Iterator<Item = PartName<'a>>,
) -> bool {
    let named = |ancestor, name| {
        matches!(ancestor, PartName::Unknown)
            || matches!(ancestor, PartName::Known(Some(part)) if part == name)
    };
    match placement {
        PartPlacement::Descendant => true,
        PartPlacement::DescendantOf(name) => ancestors.any(|ancestor| named(ancestor, name)),
        PartPlacement::DirectChild => direct,
        PartPlacement::DirectChildOrChildOf(name) => {
            direct || parent_is_direct && ancestors.next().is_some_and(|parent| named(parent, name))
        }
    }
}

fn allows_mounted_part(ancestors: &[Option<&str>], placement: PartPlacement) -> bool {
    allows_part(
        placement,
        ancestors.is_empty(),
        ancestors.len() == 1,
        ancestors.iter().rev().copied().map(PartName::Known),
    )
}

fn misplaced_part(
    tag: &'static str,
    span: Span,
    name: &'static str,
    placement: PartPlacement,
) -> crate::BlueprintError {
    ControlAttachError {
        tag,
        part: name,
        span,
        kind: ControlAttachErrorKind::Misplaced(placement),
    }
    .into()
}

fn constrained(part: &PartSpec) -> bool {
    part.min_count > 0 || part.max_count.is_some() || part.placement != PartPlacement::Descendant
}

fn has_part_constraints(spec: &TagSpec) -> bool {
    spec.parts().iter().any(constrained)
}

fn needs_part_validation(spec: &TagSpec) -> bool {
    has_part_constraints(spec)
        || !spec.projections().is_empty()
        || !spec.control_metadata().keyed_parts.is_empty()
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
    owner: TagSpec,
    span: Span,
    parts: SmallVec<[PartCount; 4]>,
    keys: PartKeys,
}

struct PartKeys {
    owner: TagSpec,
    complete: bool,
    dynamic: FxHashSet<&'static str>,
    literals: FxHashMap<&'static str, FxHashSet<SmolStr>>,
    scoped_keys: FxHashSet<(&'static str, SmolStr, Option<SmolStr>)>,
}

impl PartKeys {
    fn new(owner: TagSpec) -> Self {
        Self {
            owner,
            complete: true,
            dynamic: FxHashSet::default(),
            literals: FxHashMap::default(),
            scoped_keys: FxHashSet::default(),
        }
    }

    fn observe(
        &mut self,
        part: &str,
        key: Option<&str>,
        scope: Option<&str>,
        span: Span,
    ) -> Parsed<()> {
        let Some(name) = self
            .owner
            .control_metadata()
            .keyed_parts
            .iter()
            .find(|name| name.0 == part)
            .map(|name| name.0)
        else {
            return Ok(());
        };
        if let Some(key) = key {
            let literals = self.literals.entry(name).or_default();
            let key_owned = SmolStr::new(key);
            if (scope.is_none() && literals.contains(key))
                || (scope.is_some() && self.scoped_keys.contains(&(name, key_owned.clone(), None)))
                || !self
                    .scoped_keys
                    .insert((name, key_owned.clone(), scope.map(SmolStr::new)))
            {
                return fail(
                    span,
                    format!(
                        "`{}` has duplicate key `{key}` on part `{name}`",
                        self.owner.tag
                    ),
                );
            }
            literals.insert(key_owned);
        } else {
            self.dynamic.insert(name);
        }
        Ok(())
    }

    fn finish(self, span: Span) -> Parsed<()> {
        if self.complete {
            for part in self.owner.parts() {
                let Some(counterpart) = part.paired_key.filter(|name| !self.dynamic.contains(name))
                else {
                    continue;
                };
                let other = self.literals.get(counterpart);
                if let Some(key) = self
                    .literals
                    .get(part.name)
                    .into_iter()
                    .flatten()
                    .filter(|&key| other.is_none_or(|other| !other.contains(key)))
                    .min()
                {
                    return fail(
                        span,
                        format!(
                            "`{}` part `{}` has unmatched key `{key}` (expected part `{counterpart}`)",
                            self.owner.tag, part.name
                        ),
                    );
                }
            }
        }
        Ok(())
    }
}

fn mounted_part_key(node: &MountedNode) -> (Option<&str>, Option<&str>) {
    match node
        .props
        .iter()
        .chain(&node.rules.props)
        .rfind(|prop| prop.0 == "item-key")
    {
        Some(super::Property(_, super::PropertyValue::Literal(value), _)) => (value.as_str(), None),
        Some(_) => (None, None),
        None => (
            node.identity
                .ordinal
                .is_none()
                .then_some(node.identity.key.as_str()),
            Some(node.identity.group.as_str()),
        ),
    }
}

impl PartRequirements {
    fn new(spec: TagSpec, span: Span) -> Self {
        Self {
            owner: spec,
            span,
            keys: PartKeys::new(spec),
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

    fn observe(
        &mut self,
        name: &str,
        allows: impl Fn(PartPlacement) -> bool,
        span: Span,
        nested: Option<TagSpec>,
    ) -> Parsed<()> {
        if let Some(controller) = nested.filter(|spec| !spec.projections().is_empty())
            && let Some(part) = self
                .owner
                .projections()
                .iter()
                .filter_map(|projection| projection.part)
                .find(|part| part.0 == name)
        {
            return Err(ControlAttachError {
                tag: self.owner.tag,
                part: part.0,
                span,
                kind: ControlAttachErrorKind::ProjectionConflict {
                    controller: controller.tag,
                },
            }
            .into());
        }
        for part in &mut self.parts {
            if part.spec.name == name {
                if !allows(part.spec.placement) {
                    return Err(misplaced_part(
                        self.owner.tag,
                        span,
                        part.spec.name,
                        part.spec.placement,
                    ));
                }
                part.count += 1;
                if let Some(maximum) = part.spec.max_count
                    && part.count > maximum
                {
                    return Err(ControlAttachError {
                        tag: self.owner.tag,
                        part: part.spec.name,
                        span,
                        kind: ControlAttachErrorKind::Duplicate {
                            maximum,
                            actual: part.count,
                        },
                    }
                    .into());
                }
            }
            part.required |= part.spec.required_when == Some(name);
        }
        Ok(())
    }

    fn finish(self) -> Parsed<()> {
        for part in self.parts {
            if part.required && part.count < part.spec.min_count {
                return missing_part(self.owner.tag, self.span, part.spec, part.count);
            }
        }
        self.keys.finish(self.span)
    }
}

fn validate_parts(module: &CompiledModule, roots: &[Desired]) -> Parsed<()> {
    enum Step<'a> {
        Enter(&'a Desired),
        LeaveAncestor,
        FinishController,
    }
    let mut pending = SmallVec::<[_; 16]>::from_iter(roots.iter().rev().map(Step::Enter));
    let mut ancestors = Vec::new();
    let mut controllers = Vec::<(usize, PartRequirements)>::new();
    while let Some(step) = pending.pop() {
        let desired = match step {
            Step::Enter(desired) => desired,
            Step::LeaveAncestor => {
                ancestors.pop();
                continue;
            }
            Step::FinishController => {
                let (_, parts) = controllers.pop().expect("entered a controller");
                parts.finish()?;
                continue;
            }
        };
        let Desired {
            node,
            children,
            conditional_children,
            attachment_endpoint,
            ..
        } = desired;
        let name = node.style.part.as_deref();
        let nested = part_boundary(module, &node.tag);
        if let (Some(name), Some((start, parts))) = (name, controllers.last_mut()) {
            parts.observe(
                name,
                |placement| allows_mounted_part(&ancestors[*start..], placement),
                node.span,
                nested,
            )?;
            let (key, scope) = mounted_part_key(node);
            parts.keys.observe(name, key, scope, node.span)?;
        }
        if let Some(spec) = nested {
            let mut parts = PartRequirements::new(spec, node.span);
            if let Some(attachment) = attachment_endpoint
                .as_ref()
                .and_then(|endpoint| endpoint.attachment.as_ref())
            {
                for part in spec.parts().iter().filter(|part| {
                    part.role == crate::schema::PartRole::Decorator
                        && attachment
                            .route
                            .as_ref()
                            .is_none_or(|route| part.routes.contains(&route.as_str()))
                }) {
                    parts.observe(
                        part.name,
                        |placement| allows_mounted_part(&[], placement),
                        node.span,
                        None,
                    )?;
                }
            }
            parts.keys.complete = !conditional_children;
            controllers.push((ancestors.len(), parts));
            pending.push(Step::FinishController);
        } else {
            ancestors.push(name);
            pending.push(Step::LeaveAncestor);
        }
        pending.extend(children.iter().rev().map(Step::Enter));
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
                if needs_part_validation(&spec) && controllers.insert(id) {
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
        parts.keys.complete = false;
        live.visit(tree.children(id), &mut parts)?;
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
    fn visit(&self, children: &[NodeId], parts: &mut PartRequirements) -> Parsed<()> {
        let mut pending = SmallVec::<[_; 8]>::new();
        let mut children = children.iter();
        let mut ancestors = SmallVec::<[_; 8]>::new();
        loop {
            let Some(&id) = children.next() else {
                let Some(siblings) = pending.pop() else {
                    return Ok(());
                };
                children = siblings;
                ancestors.pop();
                continue;
            };
            let Some(node) = self.nodes.get(id).filter(|_| !self.exiting.contains(&id)) else {
                continue;
            };
            let name = self
                .proposed
                .get(&id)
                .unwrap_or(&node.style.part)
                .as_deref();
            let nested = part_boundary(self.module, &node.tag);
            if let Some(name) = name {
                parts.observe(
                    name,
                    |placement| allows_mounted_part(&ancestors, placement),
                    node.span,
                    nested,
                )?;
                let (key, scope) = mounted_part_key(node);
                parts.keys.observe(name, key, scope, node.span)?;
            }
            if nested.is_none() && !self.tree.children(id).is_empty() {
                ancestors.push(name);
                pending.push(children);
                children = self.tree.children(id).iter();
            }
        }
    }
}
