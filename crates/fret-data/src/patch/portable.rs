//! Span-free executable records and the independently checked `.fretb` container.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use super::{CompiledModule, CustomTagSpec, Entry, ExprMode};
use crate::{
    BlueprintNode, MountId, SandboxPolicy, SourceSpan, UiBlueprint, UiValue,
    blueprint::{PropExpr, source_span},
    expr::{
        CompiledExpr, ExprType, SelfMetric, VectorChannel,
        wire::{Expression, portable_literal},
    },
    sandbox::Sandbox,
    schema::{EngineRegistryPins, EngineSchemaManifest, resolve_property_effects, sha256},
};

const MAGIC: &[u8; 8] = b"FRETB\0\r\n";
const CONTAINER_VERSION: u32 = 1;
const IR_SCHEMA: u32 = 4;
const HEADER_BYTES: usize = 8 + 4 + 4 + 4 + 64;
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
type Route = (u32, SmolStr, SmolStr, Option<VectorChannel>);
type ActionTypes<'a> = BTreeMap<&'a str, Option<crate::lowering::types::LinkedType>>;

#[derive(Debug, thiserror::Error)]
pub enum FretbError {
    #[error("invalid .fretb container")]
    Container,
    #[error("unsupported .fretb format or IR schema")]
    Schema,
    #[error(".fretb content digest mismatch")]
    Digest,
    #[error(".fretb engine manifest or behavior registration mismatch")]
    Manifest,
    #[error("IR site or instruction is unsupported by this schema")]
    Unsupported,
    #[error("invalid executable IR: {0}")]
    Invalid(String),
    #[error(".fretb derived route, privacy, effect or budget table mismatch")]
    Proof,
}

/// Optional compiler output for diagnostics. Site IDs follow the executable record order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugMap {
    locations: Vec<SourceSpan>,
}

impl DebugMap {
    pub fn source_span(&self, site: u32) -> Option<SourceSpan> {
        self.locations.get(site as usize).copied()
    }
}

/// Portable executable UI declarations. The wire representation contains no source locations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompiledIr {
    declarations: Vec<ExecutableNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutableNode {
    tag: SmolStr,
    entries: Vec<ExecutableEntry>,
    children: Vec<ExecutableNode>,
    exported: bool,
    has_block: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutableEntry {
    name: Option<SmolStr>,
    annotation: Option<SmolStr>,
    value: Operand,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Operand {
    Literal(UiValue),
    ReadToken(SmolStr),
    Eval(Expression),
    Binding(Expression),
    Target(SmolStr, Expression),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContainerPayload {
    manifest: EngineSchemaManifest,
    executable: CompiledIr,
    proof: Proof,
}

#[derive(Serialize)]
struct ContainerWrite<'a> {
    manifest: &'a EngineSchemaManifest,
    executable: &'a CompiledIr,
    proof: Proof,
}

#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    routes: Vec<Route>,
    privacy: Vec<SmolStr>,
    effects: Vec<(u32, BTreeSet<crate::schema::PropertyEffect>)>,
    node_records: usize,
    binding_records: usize,
    computed_records: usize,
    expression_ops: usize,
    max_event_ops: usize,
    depth: usize,
}

impl CompiledModule {
    /// Extracts executable records and a separately owned map to authoring sites.
    pub fn compiled_ir(&self) -> Result<(CompiledIr, DebugMap), FretbError> {
        if !self.source.dependencies.is_empty() || self.portable_expressions {
            return Err(FretbError::Unsupported);
        }
        let mut map = DebugMap {
            locations: Vec::new(),
        };
        let declarations = self
            .source
            .declarations
            .iter()
            .map(|node| self.encode_node(node, &mut map))
            .collect::<Result<_, _>>()?;
        let ir = CompiledIr { declarations };
        ir.verify(self.custom_tags(), &SandboxPolicy::trusted())?;
        Ok((ir, map))
    }

    fn encode_node(
        &self,
        node: &BlueprintNode,
        map: &mut DebugMap,
    ) -> Result<ExecutableNode, FretbError> {
        map.locations.push(node.span);
        let entries = node
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                map.locations.push(entry.span);
                let encode =
                    |expr| Expression::encode(expr, &self.symbols).ok_or(FretbError::Unsupported);
                let value = match &entry.value {
                    PropExpr::Literal(_)
                        if index == 0 && matches!(node.tag.as_str(), "set" | "write-intent") =>
                    {
                        let target = super::events::target(node).map_err(invalid)?;
                        Operand::Target(
                            entry.as_str().ok_or(FretbError::Unsupported)?.into(),
                            encode(self.expression(&target).ok_or(FretbError::Unsupported)?)?,
                        )
                    }
                    PropExpr::Literal(value)
                        if portable_literal(value)
                            || focus_reference(entry.field(), value).is_some() =>
                    {
                        Operand::Literal(value.clone())
                    }
                    PropExpr::Token(path) => Operand::ReadToken(path.clone()),
                    PropExpr::WriteTarget(_) if entry.field().starts_with("bind:") => {
                        Operand::Binding(encode(
                            self.expression(entry).ok_or(FretbError::Unsupported)?,
                        )?)
                    }
                    PropExpr::Expression(source) => {
                        let expression = self.expression(entry).ok_or(FretbError::Unsupported)?;
                        Operand::Eval(if expression.self_metrics() == 0 {
                            encode(expression)?
                        } else {
                            encode_geometry_expression(self, source)?
                        })
                    }
                    _ => return Err(FretbError::Unsupported),
                };
                Ok(ExecutableEntry {
                    name: entry.name.clone(),
                    annotation: entry.annotation.clone(),
                    value,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(ExecutableNode {
            tag: node.tag.clone(),
            entries,
            exported: node.exported,
            has_block: node.has_block,
            children: node
                .children
                .iter()
                .map(|child| self.encode_node(child, map))
                .collect::<Result<_, _>>()?,
        })
    }
}

impl CompiledIr {
    /// Emits a container with the host's pinned engine manifest and recomputed proofs.
    pub fn to_fretb(
        &self,
        manifest: &EngineSchemaManifest,
        tags: &[CustomTagSpec],
    ) -> Result<Vec<u8>, FretbError> {
        check_manifest(manifest, tags)?;
        let (_, _, proof) = self.verify(tags, &SandboxPolicy::trusted())?;
        let payload = crate::schema::canonical_json::executable_to_string(&ContainerWrite {
            manifest,
            executable: self,
            proof,
        })
        .map_err(invalid)?
        .into_bytes();
        let len = u32::try_from(payload.len()).map_err(|_| FretbError::Container)?;
        if payload.len() > MAX_PAYLOAD {
            return Err(FretbError::Container);
        }
        let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len());
        bytes.extend(MAGIC);
        bytes.extend(CONTAINER_VERSION.to_le_bytes());
        bytes.extend(IR_SCHEMA.to_le_bytes());
        bytes.extend(len.to_le_bytes());
        bytes.extend(sha256::digest(&payload).bytes());
        bytes.extend(payload);
        Ok(bytes)
    }

    /// Verifies the executable and every derived table under the supplied host policy.
    pub fn load_fretb(
        bytes: &[u8],
        manifest: &EngineSchemaManifest,
        tags: &[CustomTagSpec],
        policy: &SandboxPolicy,
        namespace: Option<&MountId>,
    ) -> Result<Arc<CompiledModule>, FretbError> {
        if bytes.len() < HEADER_BYTES || !bytes.starts_with(MAGIC) {
            return Err(FretbError::Container);
        }
        let word =
            |start| u32::from_le_bytes(bytes[start..start + 4].try_into().expect("in header"));
        if word(8) != CONTAINER_VERSION || word(12) != IR_SCHEMA {
            return Err(FretbError::Schema);
        }
        let payload = &bytes[HEADER_BYTES..];
        if payload.len() > MAX_PAYLOAD || payload.len() != word(16) as usize {
            return Err(FretbError::Container);
        }
        if bytes[20..HEADER_BYTES] != *sha256::digest(payload).as_bytes() {
            return Err(FretbError::Digest);
        }
        check_manifest(manifest, tags)?;
        let text = std::str::from_utf8(payload).map_err(invalid)?;
        let wire = ContainerPayload::deserialize(
            crate::schema::canonical_json::parse_json(text).map_err(invalid)?,
        )
        .map_err(invalid)?;
        if &wire.manifest != manifest {
            return Err(FretbError::Manifest);
        }
        let (blueprint, seed, proof) = wire.executable.verify(tags, policy)?;
        if wire.proof != proof {
            return Err(FretbError::Proof);
        }
        let sandbox = Sandbox::new(policy, namespace).map_err(invalid)?;
        let program = CompiledModule::lower_linked(Arc::new(blueprint), None, tags, sandbox, seed)
            .map_err(invalid)?;
        if let Some(error) = super::validation::validate_properties(&program)
            .into_iter()
            .next()
        {
            return Err(invalid(error));
        }
        if let Some(sandbox) = &program.sandbox {
            let empty_store = crate::DataStore::new();
            for template in program.source.declarations("template") {
                let name = template.name().map_err(invalid)?;
                if program.is_entry_template(name) {
                    sandbox
                        .validate_module(&program, &empty_store, name)
                        .map_err(invalid)?;
                }
            }
        }
        Ok(Arc::new(program))
    }

    fn verify(
        &self,
        tags: &[CustomTagSpec],
        policy: &SandboxPolicy,
    ) -> Result<(UiBlueprint, CompiledModule, Proof), FretbError> {
        let mut verifier = Verifier {
            tags,
            policy,
            seed: CompiledModule {
                portable_expressions: true,
                custom_tags: tags.to_vec(),
                ..Default::default()
            },
            proof: Proof::default(),
            site: 0,
        };
        let mut blueprint = UiBlueprint::default();
        for node in &self.declarations {
            blueprint
                .declarations
                .push(verifier.node(node, Context::Document, 1)?);
        }
        verifier.seed.type_tables =
            crate::lowering::types::portable_link(&blueprint, tags).map_err(invalid)?;
        verifier.validate_dataflow(&blueprint)?;
        for template in blueprint.declarations("template") {
            verify_focus_references(&template.children, &BTreeSet::new())?;
        }
        super::admission::verify_container_axes(&verifier.seed, &blueprint).map_err(invalid)?;
        Ok((blueprint, verifier.seed, verifier.proof))
    }
}

fn check_manifest(
    expected: &EngineSchemaManifest,
    tags: &[CustomTagSpec],
) -> Result<(), FretbError> {
    let environment = CompiledModule {
        custom_tags: tags.to_vec(),
        ..Default::default()
    };
    let pins = EngineRegistryPins {
        intrinsics: expected.intrinsics.clone(),
        codecs: expected.codecs.clone(),
        directives: expected.directives.clone(),
        capabilities: expected.capabilities.clone(),
        reflection: expected.reflection.clone(),
    };
    if environment
        .engine_schema_manifest(expected.engine_contract, pins)
        .map_err(|_| FretbError::Manifest)?
        != *expected
    {
        return Err(FretbError::Manifest);
    }
    Ok(())
}

// The expression wire already represents named reads. Encode geometry operands as
// reserved read names, then turn them back into node-local operands during verification.
fn encode_geometry_expression(
    program: &CompiledModule,
    source: &str,
) -> Result<Expression, FretbError> {
    let mut text = format!("({source})");
    let parsed = fret_syntax::parse_expr(&text);
    if !parsed.is_ok() {
        return Err(FretbError::Unsupported);
    }
    let mut reads = Vec::new();
    let mut pending = vec![parsed.root()];
    while let Some(node) = pending.pop() {
        if node.kind() == fret_syntax::SyntaxKind::Query
            && let Some(name) = crate::expr::query_path(&node).map_err(invalid)?
            && let Some(metric) = SelfMetric::parse(&name)
        {
            let index = reads.len();
            let mut placeholder = format!("fret_geometry_operand_{index}");
            while program.symbols.id(&placeholder).is_some() {
                placeholder.push('_');
            }
            reads.push((node.range(), placeholder, metric));
        }
        pending.extend(node.children());
    }
    reads.sort_unstable_by_key(|(range, ..)| std::cmp::Reverse(range.start));
    for (range, placeholder, _) in &reads {
        text.replace_range(range.start as usize..range.end as usize, placeholder);
    }
    let mut symbols = program.symbols.clone();
    let metric = |name: &str| {
        reads
            .iter()
            .find_map(|(_, placeholder, metric)| (placeholder == name).then_some(*metric))
    };
    let expression = CompiledExpr::compile_expr_with_match_domains(
        &text,
        |path| {
            Ok(crate::expr::PathAccess::whole(symbols.intern(
                metric(path).map_or(path, |metric| GEOMETRY_READS[metric as usize].0),
            )))
        },
        |path| {
            metric(path)
                .map(|metric| {
                    ExprType::new(
                        crate::ValueKind::F64,
                        matches!(
                            metric,
                            SelfMetric::AvailableWidth | SelfMetric::AvailableHeight
                        ),
                    )
                })
                .or_else(|| {
                    program
                        .externs
                        .get(path)
                        .map(|(contract, _)| ExprType::new(contract.kind, contract.nullable))
                })
                .or_else(|| {
                    program
                        .path_kinds
                        .get(path)
                        .copied()
                        .map(|kind| ExprType::new(kind, false))
                })
        },
        Default::default(),
        |_| None,
    )
    .map_err(invalid)?;
    Expression::encode(&expression, &symbols).ok_or(FretbError::Unsupported)
}

const GEOMETRY_READS: [(&str, &str); 6] = [
    ("$self.width", "$(self.width)"),
    ("$self.height", "$(self.height)"),
    ("$self.content-width", "$(self.content-width)"),
    ("$self.content-height", "$(self.content-height)"),
    ("$self.available-width", "$(self.available-width)"),
    ("$self.available-height", "$(self.available-height)"),
];

fn bind_geometry_reads(
    expression: CompiledExpr,
    symbols: &crate::value::PathInterner,
) -> CompiledExpr {
    let index = |path| {
        symbols
            .resolve(path)
            .and_then(SelfMetric::parse)
            .map(|metric| metric as usize)
    };
    if !expression.dependencies().any(|path| index(path).is_some()) {
        return expression;
    }
    static OPERANDS: std::sync::OnceLock<[CompiledExpr; GEOMETRY_READS.len()]> =
        std::sync::OnceLock::new();
    let operands = OPERANDS.get_or_init(|| {
        GEOMETRY_READS.map(|(_, builtin)| {
            CompiledExpr::compile_expr(builtin, |_| {
                unreachable!("built-in metric has no path reads")
            })
            .expect("built-in geometry operand")
        })
    });
    expression.substitute(&mut |path| {
        index(path).map_or(CompiledExpr::Direct(path), |index| operands[index].clone())
    })
}

fn invalid(error: impl std::fmt::Display) -> FretbError {
    FretbError::Invalid(error.to_string())
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn focus_reference<'a>(name: &str, value: &'a UiValue) -> Option<&'a str> {
    if matches!(name, "nav-up" | "nav-down" | "nav-left" | "nav-right")
        && let UiValue::Object(reference) = value
        && reference.len() == 1
    {
        return reference
            .get("@node-ref")?
            .as_str()
            .filter(|name| identifier(name));
    }
    None
}

fn verify_focus_references<'a>(
    nodes: &'a [BlueprintNode],
    enclosing: &BTreeSet<&'a str>,
) -> Result<(), FretbError> {
    let mut handles = enclosing.clone();
    handles.extend(
        crate::lowering::types::block_handles(nodes)
            .into_iter()
            .filter_map(|(node, _)| node.text("@handle")),
    );
    for node in nodes {
        for entry in node.entries.iter() {
            if let PropExpr::Literal(value) = &entry.value
                && let Some(reference) = focus_reference(entry.field(), value)
                && !handles.contains(reference)
            {
                return Err(invalid("unknown lexical NodeRef in focus topology"));
            }
        }
        verify_focus_references(&node.children, &handles)?;
    }
    Ok(())
}

fn metadata(
    node: &ExecutableNode,
    element: bool,
    name: &str,
    value: &Operand,
) -> Result<bool, FretbError> {
    let tag = node.tag.as_str();
    let text = match value {
        Operand::Literal(value) => value.as_str(),
        _ => None,
    };
    let valid = match name {
        "@input-seat" if element || matches!(tag, "template" | "use") => {
            text.is_some_and(identifier)
        }
        "@handle" if element || tag == "use" => text.is_some_and(identifier),
        "@container-axis" if element => matches!(text, Some("inline" | "block")),
        "@attach-target" if element || tag == "use" => text.is_some_and(identifier),
        "@attach-route" if element || tag == "use" => {
            text.is_some_and(crate::blueprint::namespace_segment)
                && node
                    .entries
                    .iter()
                    .any(|entry| entry.name.as_deref() == Some("@attach-target"))
        }
        "@focus-unavailable" if element => matches!(value, Operand::Literal(UiValue::Bool(true))),
        "focus-scope" if element => {
            if let Some(name) = text
                && crate::schema::FocusScopePolicy::named(name).is_none()
            {
                return Err(invalid(format!(
                    "unimplemented focus scope policy `{name}`"
                )));
            }
            return Ok(false);
        }
        "@virtual-adapter" if element || tag == "virtual-for" => {
            text.is_some_and(|id| !id.is_empty())
        }
        "@virtual-when" if element => {
            matches!(value, Operand::Literal(UiValue::Bool(_)) | Operand::Eval(_))
        }
        "@virtual-frozen-rows" | "@virtual-frozen-cols" if element => {
            matches!(value, Operand::Literal(UiValue::U64(value)) if u32::try_from(*value).is_ok())
        }
        "capacity" | "rows" | "cols" | "overscan" if tag == "virtual-for" => {
            matches!(value, Operand::Literal(UiValue::U64(value)) if u32::try_from(*value).is_ok())
        }
        "item" | "@index" if tag == "virtual-for" => text.is_some_and(identifier),
        "@site-key" | "@derived-key"
            if matches!(tag, "if" | "else-if" | "else" | "slot" | "virtual-for") =>
        {
            text.is_some_and(|key| !key.is_empty())
        }
        "key" if tag == "use" => text.is_some_and(|key| !key.is_empty()),
        _ => return Ok(false),
    };
    if !valid {
        return Err(invalid(format!("invalid IR metadata `{name}`")));
    }
    Ok(true)
}

#[derive(Clone, Copy)]
enum Context {
    Document,
    Content,
    Handler,
    HandlerArms,
    Leaf,
}

struct Verifier<'a> {
    tags: &'a [CustomTagSpec],
    policy: &'a SandboxPolicy,
    seed: CompiledModule,
    proof: Proof,
    site: u32,
}

impl Verifier<'_> {
    fn site(&mut self) -> Result<(u32, SourceSpan), FretbError> {
        let index = self.site;
        self.site = self.site.checked_add(1).ok_or(FretbError::Unsupported)?;
        Ok((index, source_span(0, index as usize, 0)))
    }

    fn node(
        &mut self,
        node: &ExecutableNode,
        context: Context,
        depth: usize,
    ) -> Result<BlueprintNode, FretbError> {
        use Context::*;
        let (id, span) = self.site()?;
        let limits = &self.policy.limits;
        self.proof.node_records += 1;
        self.proof.depth = self.proof.depth.max(depth);
        if self.site as usize > limits.max_nodes || depth > limits.max_depth.min(48) {
            return Err(invalid("IR node or depth admission limit exceeded"));
        }
        if matches!(context, Document) && node.tag == "computed" {
            self.proof.computed_records += 1;
            limits
                .check(
                    crate::SandboxLimit::Computed,
                    self.proof.computed_records,
                    span,
                )
                .map_err(invalid)?;
        }
        let element = matches!(context, Content)
            && crate::schema::registered_tag(self.tags, &node.tag)
                .or_else(|| crate::schema::builtin_tag(&node.tag))
                .is_some();
        let next = if element {
            Content
        } else {
            match (context, node.tag.as_str()) {
                (Document, "template") => Content,
                (Document, "extern" | "state" | "computed" | "action") => Leaf,
                (Content, "if" | "else-if" | "else" | "use" | "slot" | "virtual-for") => Content,
                (Content, "on") => Handler,
                (Handler, "event-if") => HandlerArms,
                (HandlerArms, "event-arm") => Handler,
                (Handler, "emit" | "set" | "write-intent") => Leaf,
                _ => return Err(FretbError::Unsupported),
            }
        };
        if matches!(next, Leaf) && !node.children.is_empty() {
            return Err(FretbError::Unsupported);
        }
        if matches!(next, HandlerArms) && !(1..=2).contains(&node.children.len()) {
            return Err(invalid("IR event branch arity mismatch"));
        }
        if node.tag.len() > limits.max_string_bytes {
            return Err(invalid("IR tag admission limit exceeded"));
        }
        let mut entries = Vec::with_capacity(node.entries.len());
        let mut seen = BTreeSet::new();
        for (index, entry) in node.entries.iter().enumerate() {
            let (_, span) = self.site()?;
            if self.site as usize > limits.max_nodes {
                return Err(invalid("IR field admission limit exceeded"));
            }
            if let Some(name) = &entry.name {
                // The source form can request both axes with two distinct directives.
                if !seen.insert(name) && name != "@container-axis" {
                    return Err(invalid("duplicate IR site field"));
                }
                if metadata(node, element, name, &entry.value)? {
                    if entry.annotation.is_some() {
                        return Err(invalid("IR metadata cannot carry an annotation"));
                    }
                } else if element {
                    let property = name.strip_prefix("bind:").unwrap_or(name);
                    if property.starts_with("on-") || matches!(property, "cue" | "haptic") {
                        return Err(FretbError::Unsupported);
                    }
                    let effects = resolve_property_effects(&node.tag, property, self.tags)
                        .ok_or(FretbError::Unsupported)?;
                    self.proof.effects.push((id, effects));
                } else if !matches!(
                    name.as_str(),
                    "@type" | "@codec" | "@secret" | "@nullable" | "read-only" | "type" | "arg"
                ) {
                    return Err(FretbError::Unsupported);
                }
            } else if element {
                return Err(FretbError::Unsupported);
            }
            let value = match &entry.value {
                Operand::Literal(value)
                    if portable_literal(value)
                        || focus_reference(entry.name.as_deref().unwrap_or(""), value)
                            .is_some() =>
                {
                    if value
                        .as_str()
                        .or_else(|| focus_reference(entry.name.as_deref().unwrap_or(""), value))
                        .is_some_and(|value| value.len() > limits.max_string_bytes)
                    {
                        return Err(invalid("IR string admission limit exceeded"));
                    }
                    PropExpr::Literal(value.clone())
                }
                Operand::ReadToken(path) if crate::value::is_system_token(path) => {
                    if path.len() > limits.max_string_bytes || limits.max_expr_ops == 0 {
                        return Err(invalid("IR token admission limit exceeded"));
                    }
                    self.proof.binding_records += 1;
                    self.proof.expression_ops += 1;
                    PropExpr::Token(path.clone())
                }
                Operand::Eval(expression) => {
                    let reference: SmolStr = format!("ir:{}", span.start).into();
                    let linked =
                        self.expression(expression, ExprMode::Value, reference.clone(), span)?;
                    if linked.self_metrics() != 0 && !element {
                        return Err(invalid("IR geometry reads require a node property"));
                    }
                    PropExpr::Expression(reference)
                }
                Operand::Binding(expression)
                    if element
                        && entry
                            .name
                            .as_ref()
                            .is_some_and(|name| name.starts_with("bind:")) =>
                {
                    let reference: SmolStr = format!("ir:{}", span.start).into();
                    let linked =
                        self.expression(expression, ExprMode::Target, reference.clone(), span)?;
                    if linked.path_access().is_none() {
                        return Err(invalid("IR binding must resolve to a path"));
                    }
                    PropExpr::WriteTarget(reference)
                }
                Operand::Target(path, expression)
                    if index == 0 && matches!(node.tag.as_str(), "set" | "write-intent") =>
                {
                    let linked =
                        self.expression(expression, ExprMode::Target, path.clone(), span)?;
                    if linked.path_access().is_none() {
                        return Err(invalid("IR write target must resolve to a path"));
                    }
                    PropExpr::Literal(UiValue::from(path.as_str()))
                }
                _ => return Err(FretbError::Unsupported),
            };
            entries.push(Entry {
                name: entry.name.clone(),
                annotation: entry.annotation.clone(),
                value,
                span,
            });
        }
        let required_arg = |index: usize| {
            entries
                .iter()
                .filter(|entry| entry.name.is_none())
                .nth(index)
        };
        if node.tag == "virtual-for"
            && (!seen.iter().any(|key| *key == "@virtual-adapter")
                || !seen.iter().any(|key| *key == "item")
                || required_arg(0).is_some())
        {
            return Err(invalid("IR virtual loop requires an adapter and item"));
        }
        if matches!(node.tag.as_str(), "use" | "slot")
            && (required_arg(0).and_then(Entry::as_str).is_none() || required_arg(1).is_some())
        {
            return Err(invalid("invalid IR template call or slot name"));
        }
        if matches!(node.tag.as_str(), "set" | "write-intent")
            && (entries.len() != 2 || required_arg(1).is_none())
        {
            return Err(invalid("IR write requires exactly two operands"));
        }
        let before_children = self.proof.node_records;
        let children = node
            .children
            .iter()
            .map(|child| self.node(child, next, depth + 1))
            .collect::<Result<_, _>>()?;
        if !element && node.tag == "on" {
            let operations = self.proof.node_records - before_children;
            self.policy
                .limits
                .check(crate::SandboxLimit::EventOps, operations, span)
                .map_err(invalid)?;
            self.proof.max_event_ops = self.proof.max_event_ops.max(operations);
        }
        Ok(BlueprintNode {
            tag: node.tag.clone(),
            entries: entries.into(),
            children,
            span,
            exported: node.exported,
            has_block: node.has_block,
        })
    }

    fn expression(
        &mut self,
        expression: &Expression,
        mode: ExprMode,
        name: SmolStr,
        span: SourceSpan,
    ) -> Result<CompiledExpr, FretbError> {
        let limits = &self.policy.limits;
        let linked = expression
            .decode(
                &mut self.seed.symbols,
                limits.max_expr_ops,
                limits.max_string_bytes,
            )
            .ok_or_else(|| invalid("invalid or over-budget IR expression"))?;
        let linked = bind_geometry_reads(linked, &self.seed.symbols);
        self.proof.binding_records += 1;
        self.proof.expression_ops += linked.op_count(&mut |_| 1);
        if self.proof.binding_records > limits.max_bindings {
            return Err(invalid("IR binding admission limit exceeded"));
        }
        self.seed
            .expressions
            .insert((mode, name, span), linked.clone());
        Ok(linked)
    }

    fn validate_dataflow(&mut self, blueprint: &UiBlueprint) -> Result<(), FretbError> {
        let mut types = BTreeMap::new();
        let mut private = BTreeSet::new();
        let mut derived = BTreeMap::new();
        let mut actions = BTreeMap::new();
        let mut mutation = BTreeMap::new();
        for node in &blueprint.declarations {
            let name = node.name().map_err(invalid)?;
            match node.tag.as_str() {
                "extern" | "state" | "computed" => {
                    let link = self
                        .seed
                        .type_tables
                        .get(node.span)
                        .ok_or_else(|| invalid("unlinked IR declaration"))?;
                    let ty = PortableType::linked(&link)?;
                    if types.insert(name, ty).is_some() {
                        return Err(invalid("duplicate IR path"));
                    }
                    if node.prop("@secret").is_some() {
                        private.insert(name);
                    }
                    if node.tag == "state" {
                        mutation.insert(name, "set");
                    } else if node.tag == "extern" && !node.flag("read-only") {
                        mutation.insert(name, "write-intent");
                    }
                    if matches!(node.tag.as_str(), "state" | "computed") {
                        derived.insert(name, node.require_arg(1).map_err(invalid)?);
                    }
                }
                "action"
                    if actions
                        .insert(name, self.seed.type_tables.get(node.span))
                        .is_some() =>
                {
                    return Err(invalid("duplicate IR action"));
                }
                _ => {}
            }
        }
        let mut pending = BTreeMap::new();
        let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut ready = VecDeque::new();
        for (&name, entry) in &derived {
            let reads = self.reads(entry)?;
            if !reads
                .iter()
                .all(|read| types.contains_key(*read) || crate::value::is_system_token(read))
            {
                return Err(invalid("undeclared IR definition dependency"));
            }
            let expected = types[name];
            if self
                .kind(entry, &types)
                .is_none_or(|actual| !type_accepts(expected, actual))
            {
                return Err(invalid("IR definition type mismatch"));
            }
            let mut count = 0;
            for read in reads {
                if derived.contains_key(read) {
                    count += 1;
                    dependents.entry(read).or_default().push(name);
                } else if private.contains(read) {
                    private.insert(name);
                }
            }
            pending.insert(name, count);
            if count == 0 {
                ready.push_back(name);
            }
        }
        let mut visited = 0;
        while let Some(name) = ready.pop_front() {
            visited += 1;
            let secret = private.contains(name);
            for dependent in dependents.remove(name).into_iter().flatten() {
                if secret {
                    private.insert(dependent);
                }
                let count = pending.get_mut(dependent).expect("indexed dependency");
                *count -= 1;
                if *count == 0 {
                    ready.push_back(dependent);
                }
            }
        }
        if visited != pending.len() {
            return Err(invalid("cyclic IR definition dependencies"));
        }
        self.proof
            .privacy
            .extend(private.iter().copied().map(SmolStr::new));
        let mut routes = Vec::new();
        let dataflow = Dataflow {
            types: &types,
            private: &private,
            actions: &actions,
            mutation: &mutation,
        };
        for template in blueprint.declarations("template") {
            self.check_content(&template.children, &dataflow, &mut Vec::new(), &mut routes)?;
        }
        self.proof.routes = routes;
        if self.proof.binding_records > self.policy.limits.max_bindings {
            return Err(invalid("IR binding admission limit exceeded"));
        }
        Ok(())
    }

    fn reads<'a>(&'a self, entry: &'a Entry) -> Result<Vec<&'a str>, FretbError> {
        match &entry.value {
            PropExpr::Token(path) => Ok(vec![path]),
            PropExpr::Literal(_) => Ok(Vec::new()),
            _ => self
                .seed
                .expression(entry)
                .ok_or_else(|| invalid("missing executable expression"))?
                .dependencies()
                .map(|path| {
                    self.seed
                        .symbols
                        .resolve(path)
                        .ok_or_else(|| invalid("invalid expression symbol"))
                })
                .collect(),
        }
    }

    fn kind(&self, entry: &Entry, types: &BTreeMap<&str, PortableType>) -> Option<PortableType> {
        if let Some(value) = entry.literal() {
            return Some(PortableType::Scalar(ExprType::new((&value).into(), false)));
        }
        if let PropExpr::Token(name) = &entry.value {
            return system_type(name).map(PortableType::Scalar);
        }
        let expr = self.seed.expression(entry)?;
        if let Some(access) = expr.path_access()
            && let Some(&base) = types.get(self.seed.symbols.resolve(access.base)?)
        {
            return route_type(base, access.channel).ok();
        }
        expr.infer_type(
            &mut |id| {
                let name = self.seed.symbols.resolve(id)?;
                types
                    .get(name)
                    .and_then(|ty| ty.scalar())
                    .or_else(|| system_type(name))
            },
            true,
        )
        .map(PortableType::Scalar)
    }

    fn check_content<'a>(
        &self,
        nodes: &'a [BlueprintNode],
        dataflow: &Dataflow<'_>,
        locals: &mut Vec<&'a str>,
        routes: &mut Vec<Route>,
    ) -> Result<(), FretbError> {
        let Dataflow {
            types,
            private,
            actions,
            mutation,
        } = *dataflow;
        for node in nodes {
            for entry in &*node.entries {
                let reads = self.reads(entry)?;
                if reads.iter().any(|read| private.contains(read)) {
                    return Err(invalid("secret read controls an observable IR site"));
                }
                if reads.iter().any(|read| {
                    !types.contains_key(*read)
                        && !crate::value::is_system_token(read)
                        && !locals.contains(&crate::blueprint::path_head(read))
                }) {
                    return Err(invalid("undeclared IR read"));
                }
                if entry.field().starts_with("bind:") {
                    let access = self
                        .seed
                        .expression(entry)
                        .and_then(CompiledExpr::path_access)
                        .ok_or_else(|| invalid("invalid IR binding route"))?;
                    let name = self
                        .seed
                        .symbols
                        .resolve(access.base)
                        .ok_or_else(|| invalid("invalid IR binding symbol"))?;
                    if !mutation.contains_key(name)
                        || locals.contains(&crate::blueprint::path_head(name))
                    {
                        return Err(invalid("IR binding route is read-only"));
                    }
                    route_type(types[name], access.channel)?;
                    routes.push((
                        entry.span.start as u32,
                        entry.field().into(),
                        name.into(),
                        access.channel,
                    ));
                }
            }
            match node.tag.as_str() {
                "on" => routes.push((
                    node.span.start as u32,
                    "event".into(),
                    node.name().map_err(invalid)?.into(),
                    None,
                )),
                "if" | "else-if" | "event-if" => {
                    if self.kind(node.require_arg(0).map_err(invalid)?, types)
                        != Some(PortableType::Scalar(ExprType::new(
                            crate::ValueKind::Bool,
                            false,
                        )))
                    {
                        return Err(invalid("IR branch requires a non-null Boolean"));
                    }
                }
                "emit" => {
                    let name = node.name().map_err(invalid)?;
                    let ty = actions
                        .get(name)
                        .ok_or_else(|| invalid("undeclared IR action target"))?;
                    match (ty, node.prop("arg")) {
                        (None, None) => (),
                        (Some(ty), Some(arg)) => {
                            let expected = PortableType::linked(ty)?;
                            if self
                                .kind(arg, types)
                                .is_none_or(|actual| !type_accepts(expected, actual))
                            {
                                return Err(invalid("IR action payload type mismatch"));
                            }
                        }
                        _ => return Err(invalid("IR action arity mismatch")),
                    }
                    routes.push((node.span.start as u32, "emit".into(), name.into(), None));
                }
                "set" | "write-intent" => {
                    let target = super::events::target(node).map_err(invalid)?;
                    let access = self
                        .seed
                        .expression(&target)
                        .and_then(CompiledExpr::path_access)
                        .ok_or_else(|| invalid("invalid IR write route"))?;
                    let name = self
                        .seed
                        .symbols
                        .resolve(access.base)
                        .ok_or_else(|| invalid("invalid IR target symbol"))?;
                    if private.contains(name) {
                        return Err(invalid("IR write route is private"));
                    }
                    if mutation.get(name).copied() != Some(node.tag.as_str())
                        || locals.contains(&crate::blueprint::path_head(name))
                    {
                        return Err(invalid(
                            "IR write route is read-only or uses the wrong operation",
                        ));
                    }
                    let expected = route_type(types[name], access.channel)?;
                    if self
                        .kind(node.require_arg(1).map_err(invalid)?, types)
                        .is_none_or(|actual| !type_accepts(expected, actual))
                    {
                        return Err(invalid("IR write value type mismatch"));
                    }
                    routes.push((
                        node.span.start as u32,
                        node.tag.clone(),
                        name.into(),
                        access.channel,
                    ));
                }
                _ => {}
            }
            let enclosing = locals.len();
            if node.tag == "virtual-for" {
                locals.extend(node.text("item"));
                locals.extend(node.text("@index"));
            }
            self.check_content(&node.children, dataflow, locals, routes)?;
            locals.truncate(enclosing);
        }
        Ok(())
    }
}

struct Dataflow<'a> {
    types: &'a BTreeMap<&'a str, PortableType>,
    private: &'a BTreeSet<&'a str>,
    actions: &'a ActionTypes<'a>,
    mutation: &'a BTreeMap<&'a str, &'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PortableType {
    Scalar(ExprType),
    RowKey { nullable: bool },
}

impl PortableType {
    fn linked(ty: &crate::lowering::types::LinkedType) -> Result<Self, FretbError> {
        let (kind, nullable) = ty.storage();
        if ty.is_row_key() {
            Ok(Self::RowKey { nullable })
        } else {
            Ok(Self::Scalar(ExprType::new(
                kind.ok_or(FretbError::Unsupported)?,
                nullable,
            )))
        }
    }

    fn scalar(self) -> Option<ExprType> {
        match self {
            Self::Scalar(ty) => Some(ty),
            Self::RowKey { .. } => None,
        }
    }
}

fn route_type(
    base: PortableType,
    channel: Option<VectorChannel>,
) -> Result<PortableType, FretbError> {
    use crate::ValueKind::*;

    let Some(channel) = channel else {
        return Ok(base);
    };
    let width = match base.scalar().map(|ty| ty.kind) {
        Some(Vec2) => 2,
        Some(Vec3) => 3,
        Some(Vec4) => 4,
        _ => 0,
    };
    if channel.index() >= width {
        return Err(invalid("IR route channel is outside the declared vector"));
    }
    Ok(PortableType::Scalar(ExprType::new(F64, false)))
}

fn system_type(name: &str) -> Option<ExprType> {
    use crate::ValueKind::*;

    let kind = match name {
        "$env.vw" | "$env.vh" | "$env.safe-top" | "$env.safe-right" | "$env.safe-bottom"
        | "$env.safe-left" | "$env.dpi" | "$env.scale" | "$env.font-scale"
        | "$env.hdr-headroom" => F64,
        "$env.safe-area" => Vec4,
        "$env.bp" | "$locale.dir" | "$locale.tag" | "ui.input.device" => Str,
        "$locale.rev" => I64,
        "$env.high-contrast" | "$env.reduced-transparency" | "$env.reduced-motion" => Bool,
        "$env.color-scheme" => return Some(ExprType::new(Str, true)),
        input => match input.strip_prefix("$input.")?.rsplit('.').next()? {
            "device" | "glyph-family" => Str,
            "engaged" => Bool,
            _ => return None,
        },
    };
    Some(ExprType::new(kind, false))
}

fn type_accepts(expected: PortableType, actual: PortableType) -> bool {
    use crate::ValueKind::{I64, Null, Str, U64};
    use PortableType::{RowKey, Scalar};
    match (expected, actual) {
        (Scalar(expected), Scalar(actual)) => {
            expected.nullable && actual.kind == Null
                || expected.kind == actual.kind && (expected.nullable || !actual.nullable)
        }
        (RowKey { nullable }, Scalar(actual)) => {
            nullable && actual.kind == Null
                || matches!(actual.kind, I64 | U64 | Str) && (nullable || !actual.nullable)
        }
        (RowKey { nullable }, RowKey { nullable: actual }) => nullable || !actual,
        (Scalar(_), RowKey { .. }) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DataStore, parse_blueprint, patch::MountOptions};
    use fret_core::{ChangeSource, EventKind, UiTree};

    fn fixture() -> (Arc<CompiledModule>, EngineSchemaManifest) {
        let source = r#"@fret(1)
extern count: Int
extern secret draft: String
action apply(Int)
template Main {
    button { key: "apply"; width: 100% - 40px; on click => emit apply(count + 1); }
}
"#;
        let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
        let manifest = manifest(&module);
        (module, manifest)
    }

    fn manifest(module: &CompiledModule) -> EngineSchemaManifest {
        let digest = "0".repeat(64);
        module
            .engine_schema_manifest(
                1,
                EngineRegistryPins {
                    intrinsics: digest.clone(),
                    codecs: digest.clone(),
                    directives: digest.clone(),
                    capabilities: digest.clone(),
                    reflection: digest,
                },
            )
            .unwrap()
    }

    fn change_payload(bytes: &[u8], edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut payload: serde_json::Value =
            serde_json::from_slice(&bytes[HEADER_BYTES..]).unwrap();
        edit(&mut payload);
        let payload = serde_json::to_vec(&payload).unwrap();
        let mut bytes = bytes[..HEADER_BYTES].to_vec();
        bytes[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes[20..HEADER_BYTES].copy_from_slice(sha256::digest(&payload).as_bytes());
        bytes.extend(payload);
        bytes
    }

    #[test]
    fn container_axis_is_proved_from_executable_geometry() {
        use fret_core::layout::{LayoutPass, ViewportMetrics};

        let (_, manifest) = fixture();
        let module = parse_blueprint(
            r#"@fret(1)
            template Main {
                text @container(axis: inline) {
                    key: "probe"; width: 180px; height: $(self.width); value: f"{$(self.height)}";
                }
            }"#,
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let bytes = module
            .compiled_ir()
            .unwrap()
            .0
            .to_fretb(&manifest, &[])
            .unwrap();
        let load = |bytes: &[u8]| {
            CompiledIr::load_fretb(bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
        };
        let port = load(&bytes).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = port
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "probe").unwrap();
        for _ in 0..3 {
            tree.layout(LayoutPass::new(ViewportMetrics::new([200.0; 2])));
            mount.flush(&mut tree, &mut store).unwrap();
        }
        assert_eq!(tree.layout_metrics(node)[..2], [180.0, 180.0]);
        assert_eq!(
            tree.kind(node),
            Some(&fret_core::NodeKind::Text("180".into()))
        );

        for strip_annotation in [false, true] {
            let tampered = change_payload(&bytes, |payload| {
                let entries = payload["executable"]["declarations"][0]["children"][0]["entries"]
                    .as_array_mut()
                    .unwrap();
                let width = entries
                    .iter_mut()
                    .find(|entry| entry["name"] == "width")
                    .unwrap();
                width["value"] = serde_json::json!({"Eval": {"Read": "$self.width"}});
                if strip_annotation {
                    entries.retain(|entry| entry["name"] != "@container-axis");
                }
            });
            assert!(
                matches!(load(&tampered), Err(FretbError::Invalid(message)) if message.contains("@container"))
            );
        }
    }

    #[test]
    fn container_axis_rejects_a_gutter_or_cross_axis_constraint_in_the_ir() {
        use fret_core::layout::Overflow::{Auto, Visible};
        let tags = [CustomTagSpec::new("scroller", &[]).with_default_overflow(Visible, Auto)];
        let module = parse_blueprint(
            r#"@fret(1)
            template Main {
                scroller {
                    width: 180px; scroll-mode: "reserve"; aspect-ratio: null;
                    box @container(axis: inline) {
                        width: 100%; min-width: 0px; height: $(self.width);
                    }
                }
            }"#,
        )
        .unwrap()
        .compile(&tags)
        .unwrap();
        let manifest = manifest(&module);
        let bytes = module
            .compiled_ir()
            .unwrap()
            .0
            .to_fretb(&manifest, &tags)
            .unwrap();
        for (property, value) in [("scroll-mode", "auto"), ("aspect-ratio", "2 / 1")] {
            let changed = change_payload(&bytes, |payload| {
                let entries = payload["executable"]["declarations"][0]["children"][0]["entries"]
                    .as_array_mut()
                    .unwrap();
                entries
                    .iter_mut()
                    .find(|entry| entry["name"] == property)
                    .unwrap()["value"] = serde_json::json!({"Literal": UiValue::from(value)});
            });
            let result =
                CompiledIr::load_fretb(&changed, &manifest, &tags, &SandboxPolicy::trusted(), None);
            assert!(
                matches!(result, Err(FretbError::Invalid(message)) if message.contains("@container"))
            );
        }
    }

    #[test]
    fn span_free_ir_round_trip_runs_verified_code_and_enforces_host_grants() {
        let (module, manifest) = fixture();
        let (ir, debug) = module.compiled_ir().unwrap();
        assert!(debug.source_span(0).unwrap().start > 0);
        let original = serde_json::to_string(&ir).unwrap();
        assert!(!original.contains("file_id") && !original.contains("span"));
        let edited = parse_blueprint("@fret(1)\n\nextern count: Int\nextern secret draft: String\naction apply(Int)\ntemplate Main { button { key: \"apply\"; width: 100% - 40px; on click => emit apply(count + 1); } }\n")
            .unwrap().compile(&[]).unwrap().compiled_ir().unwrap();
        assert_ne!(debug, edited.1);
        assert_eq!(ir, edited.0);
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let program =
            CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
                .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let count = store.path("count");
        assert!(store.set(count, UiValue::I64(9)));
        let mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let button = tree.find_by_key(mount.root(), "apply").unwrap();
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
        assert!(matches!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>()
                .as_slice(),
            [fret_core::UiAction::Trigger {
                payload: Some(UiValue::I64(10)),
                ..
            }]
        ));
        let namespace = MountId("mod.proof".into());
        let policy = SandboxPolicy::for_mount(namespace.clone());
        assert!(CompiledIr::load_fretb(&bytes, &manifest, &[], &policy, Some(&namespace)).is_err());
    }

    #[test]
    fn recomputed_digest_cannot_authorize_tampered_tables_or_secret_reads() {
        let (module, manifest) = fixture();
        let bytes = module
            .compiled_ir()
            .unwrap()
            .0
            .to_fretb(&manifest, &[])
            .unwrap();
        let load = |bytes: &[u8]| {
            CompiledIr::load_fretb(bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
        };
        for field in [
            "routes",
            "privacy",
            "effects",
            "expression_ops",
            "max_event_ops",
        ] {
            let tampered = change_payload(&bytes, |payload| {
                let value = &mut payload["proof"][field];
                *value = if value.is_array() {
                    serde_json::json!([])
                } else {
                    serde_json::json!(0)
                };
            });
            assert!(matches!(load(&tampered), Err(FretbError::Proof)), "{field}");
        }
        let mut policy = SandboxPolicy::trusted();
        policy.limits.max_event_ops = 0;
        assert!(matches!(
            CompiledIr::load_fretb(&bytes, &manifest, &[], &policy, None),
            Err(FretbError::Invalid(message)) if message.contains("EventOps limit of 0")
        ));
        let tampered = change_payload(&bytes, |payload| {
            let argument = &mut payload["executable"]["declarations"][3]["children"][0]["children"]
                [0]["children"][0]["entries"][1]["value"];
            assert!(argument.get("Eval").is_some());
            *argument = serde_json::json!({"Eval": {"Read": "draft"}});
        });
        assert!(
            matches!(load(&tampered), Err(FretbError::Invalid(message)) if message.contains("secret"))
        );
    }

    #[test]
    fn executable_constants_round_trip_with_exact_integer_widths() {
        let values = [
            UiValue::I64(9_007_199_254_740_993),
            UiValue::I64(i64::MIN),
            UiValue::U64(u64::MAX),
            UiValue::Color(fret_render::Color::from_linear(4.0, -0.25, 1.5, 0.5)),
        ];
        let wire = crate::schema::canonical_json::executable_to_string(&values).unwrap();
        assert!(wire.contains("9007199254740993"));
        assert!(wire.contains("\"$u64\":\"18446744073709551615\""));
        let decoded =
            <[UiValue; 4]>::deserialize(crate::schema::canonical_json::parse_json(&wire).unwrap())
                .unwrap();
        assert_eq!(decoded, values);
    }

    #[test]
    fn verified_branches_and_write_paths_execute_within_the_pinned_namespace() {
        let (_, manifest) = fixture();
        let source = r#"@fret(1)
state count: Int = 0
extern enabled: Bool
template Main {
    if (enabled) {
        button {
            key: "step";
            value: f"Step {count}";
            on click => { if (enabled) { set count = count + 1; } }
        }
    } else { text("Disabled"); }
}
"#;
        let (ir, _) = parse_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .compiled_ir()
            .unwrap();
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let namespace = MountId("mod.proof".into());
        let mut policy = SandboxPolicy::for_mount(namespace.clone());
        policy.allow_read("enabled");
        let program =
            CompiledIr::load_fretb(&bytes, &manifest, &[], &policy, Some(&namespace)).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let enabled = store.path("enabled");
        assert!(store.set(enabled, UiValue::Bool(true)));
        let mount = program
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    namespace: Some(namespace.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let step = tree.find_by_key(mount.root(), "step").unwrap();
        assert!(tree.trigger(step, &EventKind::Click, ChangeSource::Programmatic));
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(
            store.get(store.find_path(&namespace.qualify("count")).unwrap()),
            Some(&UiValue::I64(1))
        );
    }

    #[test]
    fn vector_channel_is_recomputed_as_part_of_the_write_route() {
        let (_, manifest) = fixture();
        let source = r#"@fret(1)
extern point: Vec2
template Main { button { on click => emit write_intent(point.x, 3.0); } }
"#;
        let bytes = parse_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .compiled_ir()
            .unwrap()
            .0
            .to_fretb(&manifest, &[])
            .unwrap();
        let load = |bytes: &[u8]| {
            CompiledIr::load_fretb(bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
        };
        assert!(load(&bytes).is_ok());
        let change_channel = |channel| {
            change_payload(&bytes, |payload| {
                let target = &mut payload["executable"]["declarations"][1]["children"][0]["children"]
                    [0]["children"][0]["entries"][0]["value"]["Target"][1]["Stack"][1]["Channel"];
                assert_eq!(*target, "X");
                *target = serde_json::json!(channel);
            })
        };
        assert!(matches!(load(&change_channel("Y")), Err(FretbError::Proof)));
        assert!(
            matches!(load(&change_channel("Z")), Err(FretbError::Invalid(error)) if error.contains("outside the declared vector"))
        );
    }

    #[test]
    fn verified_gradient_constructor_preserves_hdr_components() {
        let (_, manifest) = fixture();
        let source = r#"@fret(1)
template Main {
    box { key: "hdr"; gradient: linear_gradient(15deg, [linear_rgba(3, -0.5, 0.25, 1), 0], [#ffffff, 1]); }
}
"#;
        let bytes = parse_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .compiled_ir()
            .unwrap()
            .0
            .to_fretb(&manifest, &[])
            .unwrap();
        let program =
            CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
                .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "hdr").unwrap();
        let Some(fret_render::Gradient::Linear { stops, .. }) = tree
            .style(node)
            .unwrap()
            .decoration
            .and_then(|decoration| decoration.gradient)
        else {
            panic!("missing gradient")
        };
        assert_eq!(
            stops[0].color,
            fret_render::Color::from_linear(3.0, -0.5, 0.25, 1.0)
        );
    }
}
