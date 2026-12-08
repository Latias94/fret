//! Span-free executable records and the independently checked `.fretb` container.
//!
//! FRETB2 stores the length-prefixed proof, the engine manifest SHA-256 pin, the
//! length-prefixed directory, and the declaration frames in site order. Directory
//! entries give each frame's offset (relative to the frame section), length, and
//! template name (empty for other declarations). A frame starts with its own length
//! and name followed by typed IR. Framing words are little-endian u32s and names
//! are UTF-8 with a variable-length byte count.
//!
//! A `.fretsym` payload binds the asset header fields and records one little-endian
//! `(file_id, start, len)` triple of u32s per site, starting at site zero.

use std::{
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Range,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use super::{CompiledModule, CustomTagSpec, Entry, ExprMode};
use crate::{
    BlueprintNode, MountId, SandboxPolicy, SourceSpan, UiBlueprint, UiValue, ValueKind,
    blueprint::{PropExpr, source_span},
    environment::system_type,
    expr::{
        CompiledExpr, ExprType, SelfMetric, VectorChannel,
        wire::{Expression, admit_value, portable_literal},
    },
    lowering::types::{LinkedType, context_id},
    sandbox::Sandbox,
    schema::{EngineRegistryPins, EngineSchemaManifest, resolve_property_effects, sha256},
};

const LEGACY_MAGIC: &[u8; 8] = b"FRETB\0\r\n";
const MAGIC: &[u8; 8] = b"FRETB2\r\n";
const SYMBOL_MAGIC: &[u8; 8] = b"FRETSYM\0";
const LEGACY_VERSION: u32 = 1;
const CONTAINER_VERSION: u32 = 2;
const SYMBOL_VERSION: u32 = 1;
const IR_SCHEMA: u32 = 4;
const DIGEST_BYTES: usize = 64;
const HEADER_BYTES: usize = 20 + DIGEST_BYTES;
const SYMBOL_BINDING_BYTES: usize = HEADER_BYTES - 8;
const SYMBOL_RECORD_BYTES: usize = 12;
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
type Route = (u32, SmolStr, SmolStr, Option<VectorChannel>);
type ActionTypes<'a> = BTreeMap<&'a str, Option<LinkedType>>;
type PathTypes<'a> = BTreeMap<&'a str, LinkedType>;
type SlotExports<'a> = BTreeMap<&'a str, Option<LinkedType>>;
type SlotSignature<'a> = BTreeMap<&'a str, SlotExports<'a>>;

#[derive(Debug, Clone, thiserror::Error)]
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

    /// Emits a detached `.fretsym` map associated with the supplied shipping asset.
    /// Pass the asset emitted from the IR that was returned with this map.
    pub fn to_fretsym(&self, fretb: &[u8]) -> Result<Vec<u8>, FretbError> {
        asset_payload(fretb)?;
        if self.locations.len() > (MAX_PAYLOAD - SYMBOL_BINDING_BYTES) / SYMBOL_RECORD_BYTES {
            return Err(FretbError::Container);
        }
        let mut payload =
            Vec::with_capacity(SYMBOL_BINDING_BYTES + self.locations.len() * SYMBOL_RECORD_BYTES);
        payload.extend_from_slice(&fretb[8..HEADER_BYTES]);
        for span in &self.locations {
            let start = u32::try_from(span.start).map_err(|_| FretbError::Container)?;
            let len = u32::try_from(span.len).map_err(|_| FretbError::Container)?;
            start.checked_add(len).ok_or(FretbError::Container)?;
            payload.extend(span.file_id.to_le_bytes());
            payload.extend(start.to_le_bytes());
            payload.extend(len.to_le_bytes());
        }
        container(SYMBOL_MAGIC, SYMBOL_VERSION, &payload)
    }

    /// Reads a detached symbol map and verifies its association with the shipping asset.
    pub fn from_fretsym(bytes: &[u8], fretb: &[u8]) -> Result<Self, FretbError> {
        asset_payload(fretb)?;
        let payload = checked_payload(bytes, SYMBOL_MAGIC, SYMBOL_VERSION)?;
        let (asset, records) = payload
            .split_at_checked(SYMBOL_BINDING_BYTES)
            .ok_or(FretbError::Container)?;
        if asset != &fretb[8..HEADER_BYTES] {
            return Err(FretbError::Digest);
        }
        let (records, trailing) = records.as_chunks::<SYMBOL_RECORD_BYTES>();
        if !trailing.is_empty() {
            return Err(FretbError::Container);
        }
        let locations = records
            .iter()
            .map(|record| -> Result<SourceSpan, FretbError> {
                let mut record = binary::Input::new(record);
                let file_id = record.word()?;
                let start = record.word()?;
                let len = record.word()?;
                start.checked_add(len).ok_or(FretbError::Container)?;
                Ok(source_span(file_id, start as usize, len as usize))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { locations })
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

impl ExecutableNode {
    fn template_name(&self) -> Result<&str, FretbError> {
        if self.tag != "template" {
            return Ok("");
        }
        self.entries
            .iter()
            .find(|entry| entry.name.is_none())
            .and_then(|entry| match &entry.value {
                Operand::Literal(value) => value.as_str(),
                _ => None,
            })
            .filter(|name| !name.is_empty())
            .ok_or(FretbError::Container)
    }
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
    TemplateEvent(SmolStr),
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

/// The indexed name and absolute byte span of a FRETB2 template record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FretbTemplate<'a> {
    name: &'a str,
    byte_span: Range<usize>,
}

impl<'a> FretbTemplate<'a> {
    pub fn name(&self) -> &'a str {
        self.name
    }

    /// Returns the half-open range of the frame in the original `.fretb` bytes.
    pub fn byte_span(&self) -> Range<usize> {
        self.byte_span.clone()
    }
}

/// A borrowed FRETB2 archive with checked framing and an index for lazy inspection.
/// Executable admission is performed by [`Self::load`].
#[derive(Debug)]
pub struct FretbArchive<'a> {
    manifest_pin: &'a [u8],
    proof: &'a [u8],
    records: Vec<DeclarationRecord<'a>>,
    templates: BTreeMap<&'a str, (FretbTemplate<'a>, usize)>,
}

#[derive(Debug)]
struct DeclarationRecord<'a> {
    name: &'a str,
    bytes: &'a [u8],
}

impl<'a> FretbArchive<'a> {
    /// Checks the whole payload digest, upfront proof encoding and every TOC span.
    pub fn open(bytes: &'a [u8]) -> Result<Self, FretbError> {
        let (version, payload) = asset_payload(bytes)?;
        if version != CONTAINER_VERSION {
            return Err(FretbError::Schema);
        }
        Self::from_payload(payload)
    }

    fn from_payload(payload: &'a [u8]) -> Result<Self, FretbError> {
        let mut header = binary::Input::new(payload);
        let proof = header.section()?;
        let _: Proof = binary::decode(proof, &mut binary::Budget::default())?;
        let manifest_pin = header.take(DIGEST_BYTES)?;
        let mut toc = binary::Input::new(header.section()?);
        let records_start = HEADER_BYTES + payload.len() - header.remaining().len();
        let record_area = header.remaining();
        let mut records = Vec::new();
        let mut templates = BTreeMap::new();
        let mut next = 0;
        let max_records = SandboxPolicy::trusted().limits.max_nodes;
        while !toc.remaining().is_empty() {
            if records.len() == max_records {
                return Err(FretbError::Container);
            }
            let start = toc.word()? as usize;
            let len = toc.word()? as usize;
            let name = toc.text()?;
            let end = start.checked_add(len).ok_or(FretbError::Container)?;
            if start != next {
                return Err(FretbError::Container);
            }
            let span = record_area.get(start..end).ok_or(FretbError::Container)?;
            let mut frame = binary::Input::new(span);
            if frame.word()? as usize != len || frame.text()? != name {
                return Err(FretbError::Container);
            }
            let bytes = frame.remaining();
            let is_template = binary::Input::new(bytes).text()? == "template";
            let has_name = !name.is_empty();
            if is_template != has_name {
                return Err(FretbError::Container);
            }
            if is_template {
                let item = FretbTemplate {
                    name,
                    byte_span: records_start + start..records_start + end,
                };
                if templates.insert(name, (item, records.len())).is_some() {
                    return Err(FretbError::Container);
                }
            }
            records.push(DeclarationRecord { name, bytes });
            next = end;
        }
        if next != record_area.len() {
            return Err(FretbError::Container);
        }
        Ok(Self {
            manifest_pin,
            proof,
            records,
            templates,
        })
    }

    /// Lists named template records, including internal specializations, in name order.
    pub fn templates(&self) -> impl Iterator<Item = &FretbTemplate<'a>> {
        self.templates.values().map(|(template, _)| template)
    }

    /// Decodes one declaration for inspection and checks its name against the index.
    /// Module dependencies, proof and grants are checked on executable load.
    pub fn decode_template(&self, name: &str) -> Result<Option<CompiledIr>, FretbError> {
        let Some((_, index)) = self.templates.get(name) else {
            return Ok(None);
        };
        let node = self.records[*index].decode(&mut binary::Budget::default())?;
        Ok(Some(CompiledIr {
            declarations: vec![node],
        }))
    }

    /// Loads a mountable module if `name` is an entry template. Returns `None` for
    /// absent names and internal templates. Present entries use the full admission
    /// path in [`Self::load`]. Use [`Self::entry_loader`] to share admission across
    /// multiple entry requests.
    pub fn load_entry(
        &self,
        name: &str,
        manifest: &EngineSchemaManifest,
        tags: &[CustomTagSpec],
        policy: &SandboxPolicy,
        namespace: Option<&MountId>,
    ) -> Result<Option<Arc<CompiledModule>>, FretbError> {
        self.entry_loader(manifest, tags, policy, namespace)(name)
    }

    /// Creates an entry loader bound to one host manifest, registration set,
    /// grant policy and namespace. The first indexed name triggers full module
    /// admission. Later requests reuse its result. Mount the returned module with
    /// the requested entry name to expand that screen on demand.
    pub fn entry_loader<'host>(
        &'host self,
        manifest: &'host EngineSchemaManifest,
        tags: &'host [CustomTagSpec],
        policy: &'host SandboxPolicy,
        namespace: Option<&'host MountId>,
    ) -> impl Fn(&str) -> Result<Option<Arc<CompiledModule>>, FretbError> + 'host {
        let admitted = LazyLock::new(move || self.load(manifest, tags, policy, namespace));
        move |name: &str| {
            if !self.templates.contains_key(name) {
                return Ok(None);
            }
            let program = LazyLock::force(&admitted).as_ref().map_err(Clone::clone)?;
            Ok(program.is_entry_template(name).then(|| Arc::clone(program)))
        }
    }

    /// Decodes declarations one frame at a time, recomputes the module-wide proof,
    /// and lowers and checks grants for every entry before publishing the module.
    /// Reuse the returned module to mount screens on demand under the same admission
    /// policy. Each [`CompiledModule::mount`] expands only the selected entry and its
    /// active children.
    pub fn load(
        &self,
        manifest: &EngineSchemaManifest,
        tags: &[CustomTagSpec],
        policy: &SandboxPolicy,
        namespace: Option<&MountId>,
    ) -> Result<Arc<CompiledModule>, FretbError> {
        check_manifest(manifest, tags)?;
        if self.manifest_pin != manifest.digest().as_bytes() {
            return Err(FretbError::Manifest);
        }
        let mut budget = binary::Budget::default();
        let declarations = self.records.iter().map(|record| record.decode(&mut budget));
        let (blueprint, seed, proof) = verify_declarations(declarations, tags, policy)?;
        if binary::encode(&proof)?.as_slice() != self.proof {
            return Err(FretbError::Proof);
        }
        lower_verified(blueprint, seed, tags, policy, namespace)
    }
}

impl DeclarationRecord<'_> {
    fn decode(&self, budget: &mut binary::Budget) -> Result<ExecutableNode, FretbError> {
        let node: ExecutableNode = binary::decode(self.bytes, budget)?;
        if node.template_name()? != self.name {
            return Err(FretbError::Container);
        }
        Ok(node)
    }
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
        map.locations
            .push(self.type_tables.authored_span(node.span));
        let entries = node
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                map.locations
                    .push(self.type_tables.authored_span(entry.span));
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
                            || node.tag == "@context" && entry.field() == "default"
                            || focus_reference(entry.field(), value).is_some() =>
                    {
                        Operand::Literal(value.clone())
                    }
                    PropExpr::Token(path) => Operand::ReadToken(path.clone()),
                    PropExpr::WriteTarget(_)
                        if entry.field().starts_with("bind:")
                            || node.tag == "provide" && node.flag("writable") =>
                    {
                        Operand::Binding(encode(
                            self.expression(entry).ok_or(FretbError::Unsupported)?,
                        )?)
                    }
                    PropExpr::Expression(_)
                        if node.tag == "emit"
                            && index == 0
                            && super::expand::template_event(entry).is_some() =>
                    {
                        Operand::TemplateEvent(
                            super::expand::template_event(entry)
                                .expect("local event")
                                .into(),
                        )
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
    /// Emits FRETB2 with the host's pinned engine manifest and recomputed proofs.
    pub fn to_fretb(
        &self,
        manifest: &EngineSchemaManifest,
        tags: &[CustomTagSpec],
    ) -> Result<Vec<u8>, FretbError> {
        check_manifest(manifest, tags)?;
        let (_, _, proof) = self.verify(tags, &SandboxPolicy::trusted())?;
        let mut toc = Vec::new();
        let mut records = Vec::new();
        let mut budget = binary::Budget::default();
        for node in &self.declarations {
            let name = node.template_name()?;
            let start = records.len();
            records.extend([0; 4]);
            binary::write_text(&mut records, name);
            binary::encode_into(&mut records, node, &mut budget)?;
            let len = records.len() - start;
            let len = (len as u32).to_le_bytes();
            records[start..start + 4].copy_from_slice(&len);
            toc.extend((start as u32).to_le_bytes());
            toc.extend(len);
            binary::write_text(&mut toc, name);
        }
        let proof = binary::encode(&proof)?;
        let mut payload = Vec::new();
        payload.extend((proof.len() as u32).to_le_bytes());
        payload.extend(proof);
        payload.extend_from_slice(manifest.digest().as_bytes());
        payload.extend((toc.len() as u32).to_le_bytes());
        payload.extend(toc);
        payload.extend(records);
        container(MAGIC, CONTAINER_VERSION, &payload)
    }

    /// Emits the legacy FRETB1 JSON container for consumers pinned to that format.
    pub fn to_fretb_v1(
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
        .map_err(invalid)?;
        container(LEGACY_MAGIC, LEGACY_VERSION, payload.as_bytes())
    }

    /// Verifies the executable and every derived table under the supplied host policy.
    pub fn load_fretb(
        bytes: &[u8],
        manifest: &EngineSchemaManifest,
        tags: &[CustomTagSpec],
        policy: &SandboxPolicy,
        namespace: Option<&MountId>,
    ) -> Result<Arc<CompiledModule>, FretbError> {
        let (version, payload) = asset_payload(bytes)?;
        if version == CONTAINER_VERSION {
            return FretbArchive::from_payload(payload)?.load(manifest, tags, policy, namespace);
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
        lower_verified(blueprint, seed, tags, policy, namespace)
    }

    fn verify(
        &self,
        tags: &[CustomTagSpec],
        policy: &SandboxPolicy,
    ) -> Result<(UiBlueprint, CompiledModule, Proof), FretbError> {
        verify_declarations(self.declarations.iter().map(Ok), tags, policy)
    }
}

fn lower_verified(
    blueprint: UiBlueprint,
    seed: CompiledModule,
    tags: &[CustomTagSpec],
    policy: &SandboxPolicy,
    namespace: Option<&MountId>,
) -> Result<Arc<CompiledModule>, FretbError> {
    let sandbox = Sandbox::new(policy, namespace).map_err(invalid)?;
    let program =
        CompiledModule::lower_linked(Arc::new(blueprint), None, tags, sandbox, None, seed)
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

fn verify_declarations<N: Borrow<ExecutableNode>>(
    declarations: impl IntoIterator<Item = Result<N, FretbError>>,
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
    for node in declarations {
        blueprint
            .declarations
            .push(verifier.node(node?.borrow(), Context::Document, 1)?);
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

fn container(magic: &[u8; 8], version: u32, payload: &[u8]) -> Result<Vec<u8>, FretbError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(FretbError::Container);
    }
    let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len());
    bytes.extend(magic);
    bytes.extend(version.to_le_bytes());
    bytes.extend(IR_SCHEMA.to_le_bytes());
    bytes.extend((payload.len() as u32).to_le_bytes());
    bytes.extend(sha256::digest(payload).bytes());
    bytes.extend(payload);
    Ok(bytes)
}

fn checked_payload<'a>(
    bytes: &'a [u8],
    magic: &[u8; 8],
    version: u32,
) -> Result<&'a [u8], FretbError> {
    if bytes.len() < HEADER_BYTES || !bytes.starts_with(magic) {
        return Err(FretbError::Container);
    }
    let mut header = binary::Input::new(&bytes[8..]);
    if header.word()? != version || header.word()? != IR_SCHEMA {
        return Err(FretbError::Schema);
    }
    let len = header.word()? as usize;
    let digest = header.take(DIGEST_BYTES)?;
    let payload = header.remaining();
    if len != payload.len() || len > MAX_PAYLOAD {
        return Err(FretbError::Container);
    }
    if digest != sha256::digest(payload).as_bytes() {
        return Err(FretbError::Digest);
    }
    Ok(payload)
}

fn asset_payload(bytes: &[u8]) -> Result<(u32, &[u8]), FretbError> {
    let (magic, version) = if bytes.starts_with(MAGIC) {
        (MAGIC, CONTAINER_VERSION)
    } else {
        (LEGACY_MAGIC, LEGACY_VERSION)
    };
    checked_payload(bytes, magic, version).map(|payload| (version, payload))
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
        "@bounded-max" if tag == "for" => {
            matches!(value, Operand::Literal(UiValue::U64(value)) if u32::try_from(*value).is_ok())
        }
        "item" | "@index" if matches!(tag, "for" | "virtual-for") => text.is_some_and(identifier),
        "key" if tag == "for" => text.is_some_and(|key| {
            key.is_empty() || key.split('.').all(crate::blueprint::namespace_segment)
        }),
        "@site-key" | "@derived-key"
            if matches!(
                tag,
                "if" | "else-if" | "else" | "slot" | "for" | "virtual-for"
            ) =>
        {
            text.is_some_and(|key| !key.is_empty())
        }
        "key" if tag == "use" => text.is_some_and(|key| !key.is_empty()),
        "@context-id" if matches!(tag, "@context" | "provide" | "consume") => {
            matches!(value, Operand::Literal(UiValue::U64(id)) if u32::try_from(*id).is_ok())
        }
        "writable" if tag == "provide" => matches!(value, Operand::Literal(UiValue::Bool(true))),
        "inout" | "inout-required" if matches!(tag, "consume" | "param") => {
            matches!(value, Operand::Literal(UiValue::Bool(true)))
        }
        "required" if tag == "param" => matches!(value, Operand::Literal(UiValue::Bool(true))),
        "as" if tag == "consume" => text.is_some_and(identifier),
        "@event-binder" if tag == "on" => text.is_some_and(identifier),
        _ if tag == "on" && name.starts_with("@bind:") => {
            name.strip_prefix("@bind:").is_some_and(identifier) && text.is_some_and(identifier)
        }
        _ if tag == "slot" && name.starts_with("@slot-import:") => {
            name.strip_prefix("@slot-import:").is_some_and(identifier)
                && text.is_some_and(identifier)
        }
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
    Nominal,
    PayloadFields,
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
                (Document, "@enum" | "@struct") => Nominal,
                (Nominal, "@member") | (Document, "action") => PayloadFields,
                (PayloadFields, "@payload-field")
                | (Document, "extern" | "state" | "computed" | "@context")
                | (
                    Content,
                    "param" | "state" | "computed" | "out" | "let" | "provide" | "consume",
                ) => Leaf,
                (Content, "if" | "else-if" | "else" | "use" | "slot" | "for" | "virtual-for") => {
                    Content
                }
                (Content, "event") => PayloadFields,
                (Content, "on") => Handler,
                (Handler, "event-if") => HandlerArms,
                (HandlerArms, "event-arm") => Handler,
                (Handler, "let" | "emit" | "set" | "write-intent") => Leaf,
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
                ) && !(matches!(node.tag.as_str(), "@member" | "@context" | "consume")
                    && name == "default")
                    && !(matches!(node.tag.as_str(), "use" | "slot")
                        && crate::blueprint::namespace_segment(crate::blueprint::parameter_name(
                            name,
                        )))
                    && !(node.tag == "for" && name == "in")
                    && !(node.tag == "emit" && name.strip_prefix("@arg:").is_some_and(identifier))
                {
                    return Err(FretbError::Unsupported);
                }
            } else if element {
                return Err(FretbError::Unsupported);
            }
            let value = match &entry.value {
                Operand::Literal(value)
                    if portable_literal(value)
                        || node.tag == "@context" && entry.name.as_deref() == Some("default")
                        || focus_reference(entry.name.as_deref().unwrap_or(""), value)
                            .is_some() =>
                {
                    if node.tag == "@context" && entry.name.as_deref() == Some("default") {
                        admit_value(
                            value,
                            &mut limits.max_expr_ops.min(4096),
                            limits.max_for_items,
                            limits.max_string_bytes,
                            0,
                        )
                        .ok_or_else(|| invalid("invalid or over-budget IR context default"))?;
                    }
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
                    if (element || node.tag == "use")
                        && entry
                            .name
                            .as_ref()
                            .is_some_and(|name| name.starts_with("bind:"))
                        || node.tag == "provide" && index == 1 && entry.name.is_none() =>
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
                Operand::TemplateEvent(name)
                    if index == 0
                        && node.tag == "emit"
                        && entry.name.is_none()
                        && crate::blueprint::namespace_segment(name)
                        && name.len() <= limits.max_string_bytes =>
                {
                    if entry.annotation.as_deref() == Some("@emit-dynamic") {
                        return Err(invalid("IR local event cannot use a dynamic target"));
                    }
                    PropExpr::Expression(format!("self::{name}").into())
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
        if node.tag == "for"
            && (required_arg(0).is_some()
                || !["in", "item", "key"]
                    .iter()
                    .all(|field| seen.iter().any(|key| *key == field)))
        {
            return Err(invalid("IR loop requires a list, item and key"));
        }
        if matches!(node.tag.as_str(), "use" | "slot")
            && (required_arg(0).and_then(Entry::as_str).is_none() || required_arg(1).is_some())
        {
            return Err(invalid("invalid IR template call or slot name"));
        }
        if node.tag == "provide" {
            let value = required_arg(1).ok_or_else(|| invalid("IR provider requires a value"))?;
            let writable = entries.iter().any(|entry| entry.field() == "writable");
            if writable != matches!(value.value, PropExpr::WriteTarget(_))
                || required_arg(2).is_some()
            {
                return Err(invalid("IR context provider has an invalid binding mode"));
            }
        }
        if node.tag == "consume"
            && (required_arg(1).is_some()
                || node
                    .entries
                    .iter()
                    .all(|entry| entry.name.as_deref() != Some("as")))
        {
            return Err(invalid("IR consume requires an alias"));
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
                limits.max_for_items,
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
                    if types.insert(name, link).is_some() {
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
            if !self.matches_type(entry, &types, &types[name]) {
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
        let mut templates = BTreeMap::new();
        for template in blueprint.declarations("template") {
            if templates
                .insert(template.name().map_err(invalid)?, template)
                .is_some()
            {
                return Err(invalid("duplicate IR template"));
            }
        }
        let mut slot_signatures = BTreeMap::new();
        for template in template_order(&templates)? {
            let dataflow = Dataflow {
                types: &types,
                private: &private,
                actions: &actions,
                mutation: &mutation,
                templates: &templates,
                slot_signatures: &slot_signatures,
                owner: template,
                callee: None,
            };
            let mut template_proof = TemplateProof::default();
            self.check_content(
                template.children.iter(),
                &dataflow,
                &mut Vec::new(),
                &mut template_proof,
            )?;
            slot_signatures.insert(template.span.start, template_proof.slots);
            routes.extend(template_proof.routes);
        }
        // Preserve wire order when a callee is verified before its caller.
        routes.sort_unstable_by_key(|route| route.0);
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

    fn kind(&self, entry: &Entry, types: &PathTypes<'_>) -> Option<ExprType> {
        if let Some(value) = entry.literal() {
            return Some(ExprType::new((&value).into(), false));
        }
        if let PropExpr::Token(name) = &entry.value {
            return system_type(name);
        }
        let expr = self.seed.expression(entry)?;
        if let Some(access) = expr.path_access()
            && let Some(base) = path_type(types, self.seed.symbols.resolve(access.base)?)
        {
            return route_type(&base, access.channel).ok();
        }
        expr.infer_type(
            &mut |id| {
                let name = self.seed.symbols.resolve(id)?;
                path_type(types, name)
                    .and_then(|ty| ty.graph.expr_type(ty.id))
                    .or_else(|| system_type(name))
            },
            true,
        )
    }

    fn matches_type(&self, entry: &Entry, types: &PathTypes<'_>, expected: &LinkedType) -> bool {
        if let Some(value) = entry.literal() {
            return expected.accepts(&value);
        }
        if let Some(actual) = self.direct_type(entry, types) {
            return if actual.is_row_key() {
                expected.is_row_key() && (!actual.storage().1 || expected.storage().1)
            } else {
                actual.assignable_to(expected)
            };
        }
        self.kind(entry, types).is_some_and(|actual| {
            expected.accepts_kind(actual.kind)
                && (!actual.nullable || expected.accepts_kind(crate::ValueKind::Null))
        })
    }

    fn direct_type(&self, entry: &Entry, types: &PathTypes<'_>) -> Option<LinkedType> {
        let access = self.seed.expression(entry)?.path_access()?;
        if access.channel.is_some() {
            return None;
        }
        path_type(types, self.seed.symbols.resolve(access.base)?)
    }

    fn inferred_type(&self, entry: &Entry, types: &PathTypes<'_>) -> Option<LinkedType> {
        if let Some(access) = self
            .seed
            .expression(entry)
            .and_then(CompiledExpr::path_access)
            && let Some(base) = path_type(types, self.seed.symbols.resolve(access.base)?)
        {
            return self.linked_route_type(&base, access.channel).ok();
        }
        let ty = self.kind(entry, types)?;
        let name = match ty.kind {
            ValueKind::Null => "Null",
            ValueKind::Bool => "Bool",
            ValueKind::I64 => "Int",
            ValueKind::U64 => "u64",
            ValueKind::F64 => "Number",
            ValueKind::Str => "String",
            ValueKind::Length => "Length",
            ValueKind::Color => "Color",
            ValueKind::Vec2 => "Vec2",
            ValueKind::Vec3 => "Vec3",
            ValueKind::Vec4 => "Vec4",
            ValueKind::Texture => "Texture",
            ValueKind::List | ValueKind::Object => return None,
        };
        self.seed.type_tables.portable_builtin(name, ty.nullable)
    }

    fn linked_route_type(
        &self,
        base: &LinkedType,
        channel: Option<VectorChannel>,
    ) -> Result<LinkedType, FretbError> {
        if channel.is_none() {
            return Ok(base.clone());
        }
        route_type(base, channel)?;
        // A channel shares the nullability of its backing vector.
        self.seed
            .type_tables
            .portable_builtin("Number", base.storage().1)
            .ok_or(FretbError::Unsupported)
    }

    fn check_content<'a>(
        &self,
        nodes: impl Iterator<Item = &'a BlueprintNode> + Clone,
        dataflow: &Dataflow<'_, 'a>,
        locals: &mut Vec<&'a str>,
        proof: &mut TemplateProof<'a>,
    ) -> Result<(), FretbError> {
        let Dataflow {
            types,
            private,
            actions,
            mutation,
            ..
        } = *dataflow;
        let mut scoped_types = types.clone();
        let mut scoped_private = private.clone();
        let mut scoped_mutation = mutation.clone();
        let block = locals.len();
        for node in nodes.clone().filter(|node| {
            matches!(
                node.tag.as_str(),
                "param" | "state" | "computed" | "out" | "consume"
            )
        }) {
            let name = node.text("as").unwrap_or(node.name().map_err(invalid)?);
            let ty = self
                .seed
                .type_tables
                .get(node.span)
                .ok_or_else(|| invalid("unlinked IR local declaration"))?;
            scoped_types.insert(name, ty);
            scoped_private.remove(name);
            scoped_mutation.remove(name);
            match node.tag.as_str() {
                "state" => {
                    scoped_mutation.insert(name, "set");
                }
                "param" | "consume" if node.flag("inout") => {
                    scoped_mutation.insert(name, "alias");
                }
                _ => {}
            }
            locals.push(name);
        }
        for node in nodes {
            let types = &scoped_types;
            let private = &scoped_private;
            let mutation = &scoped_mutation;
            for entry in &*node.entries {
                if node.tag == "emit"
                    && entry.name.is_none()
                    && super::expand::template_event(entry).is_some()
                {
                    continue;
                }
                let reads = self.reads(entry)?;
                if reads.iter().any(|read| {
                    private.contains(*read) || private.contains(crate::blueprint::path_head(read))
                }) {
                    return Err(invalid("secret read controls an observable IR site"));
                }
                if reads.iter().any(|read| {
                    !types.contains_key(*read)
                        && !crate::value::is_system_token(read)
                        && !locals.contains(&crate::blueprint::path_head(read))
                }) {
                    return Err(invalid("undeclared IR read"));
                }
                let provider_binding =
                    node.tag == "provide" && matches!(entry.value, PropExpr::WriteTarget(_));
                if entry.field().starts_with("bind:") || provider_binding {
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
                    if !mutation.contains_key(name) {
                        return Err(invalid("IR binding route is read-only"));
                    }
                    if provider_binding {
                        let actual = self.linked_route_type(&types[name], access.channel)?;
                        let expected = self.seed.type_tables.get(node.span);
                        if expected.as_ref() != Some(&actual) {
                            return Err(invalid("IR writable context provider type mismatch"));
                        }
                    } else if access.channel.is_some() {
                        route_type(&types[name], access.channel)?;
                    }
                    proof.routes.push((
                        entry.span.start as u32,
                        if provider_binding {
                            "provide".into()
                        } else {
                            entry.field().into()
                        },
                        name.into(),
                        access.channel,
                    ));
                }
            }
            match node.tag.as_str() {
                "provide" | "consume" => {
                    context_id(node).ok_or_else(|| invalid("missing IR nominal context"))?;
                    let ty = self
                        .seed
                        .type_tables
                        .get(node.span)
                        .ok_or_else(|| invalid("unlinked IR context use"))?;
                    let entry = if node.tag == "provide" {
                        Some(node.require_arg(1).map_err(invalid)?)
                    } else {
                        node.prop("default")
                    };
                    if let Some(entry) = entry {
                        let valid = match &entry.value {
                            PropExpr::WriteTarget(_) => true,
                            PropExpr::Token(_) => self
                                .inferred_type(entry, types)
                                .is_some_and(|actual| actual.assignable_to(&ty)),
                            _ => self.matches_type(entry, types, &ty),
                        };
                        if !valid {
                            return Err(invalid("IR context value type mismatch"));
                        }
                    }
                }
                "on" => proof.routes.push((
                    node.span.start as u32,
                    "event".into(),
                    node.name().map_err(invalid)?.into(),
                    None,
                )),
                "if" | "else-if" | "event-if" => {
                    if self.kind(node.require_arg(0).map_err(invalid)?, types)
                        != Some(ExprType::new(crate::ValueKind::Bool, false))
                    {
                        return Err(invalid("IR branch requires a non-null Boolean"));
                    }
                }
                "emit" => {
                    let target = node.require_arg(0).map_err(invalid)?;
                    let (route, name, ty) =
                        if let Some(event) = super::expand::template_event(target) {
                            let declaration = template_event(dataflow.owner, event)?;
                            (
                                "local event",
                                event,
                                self.seed.type_tables.get(declaration.span),
                            )
                        } else {
                            let name = node.name().map_err(invalid)?;
                            let ty = actions
                                .get(name)
                                .ok_or_else(|| invalid("undeclared IR action target"))?;
                            ("emit", name, ty.clone())
                        };
                    self.check_payload(node, types, ty.as_ref())?;
                    proof
                        .routes
                        .push((node.span.start as u32, route.into(), name.into(), None));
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
                    if private.contains(name) || private.contains(crate::blueprint::path_head(name))
                    {
                        return Err(invalid("IR write route is private"));
                    }
                    if !mutation
                        .get(name)
                        .is_some_and(|mode| *mode == node.tag.as_str() || *mode == "alias")
                    {
                        return Err(invalid(
                            "IR write route is read-only or uses the wrong operation",
                        ));
                    }
                    let entry = node.require_arg(1).map_err(invalid)?;
                    let valid = if access.channel.is_some() {
                        let expected = route_type(&types[name], access.channel)?;
                        self.kind(entry, types)
                            .is_some_and(|actual| type_accepts(expected, actual))
                    } else {
                        self.matches_type(entry, types, &types[name])
                    };
                    if !valid {
                        return Err(invalid("IR write value type mismatch"));
                    }
                    proof.routes.push((
                        node.span.start as u32,
                        node.tag.clone(),
                        name.into(),
                        access.channel,
                    ));
                }
                _ => {}
            }
            self.check_children(
                node,
                &Dataflow {
                    types,
                    private,
                    mutation,
                    ..*dataflow
                },
                locals,
                proof,
            )?;
            if node.tag == "let" {
                let name = node.name().map_err(invalid)?;
                if name != "_" {
                    let value = node.require_arg(1).map_err(invalid)?;
                    let inferred = self.inferred_type(value, types);
                    let declared = self.seed.type_tables.get(node.span);
                    if let Some(expected) = &declared
                        && inferred.is_some()
                        && !self.matches_type(value, types, expected)
                    {
                        return Err(invalid("IR let initializer type mismatch"));
                    }
                    locals.push(name);
                    scoped_private.remove(name);
                    scoped_mutation.remove(name);
                    if let Some(ty) = declared.or(inferred) {
                        scoped_types.insert(name, ty);
                    } else {
                        scoped_types.remove(name);
                    }
                }
            }
        }
        locals.truncate(block);
        Ok(())
    }

    fn check_payload(
        &self,
        node: &BlueprintNode,
        types: &PathTypes<'_>,
        ty: Option<&LinkedType>,
    ) -> Result<(), FretbError> {
        let count = super::expand::emit_fields(node).count();
        let positional = node.prop("arg");
        if let Some(ty) = ty
            && let Some(crate::schema::Type::PayloadFields(fields)) = ty.graph.get_type(ty.id)
            && count != 0
        {
            if positional.is_some()
                || fields.len() != count
                || super::expand::emit_fields(node).any(|(field, entry)| {
                    ty.field(field)
                        .is_none_or(|field| !self.matches_type(entry, types, &field))
                })
            {
                return Err(invalid("IR named payload type mismatch"));
            }
        } else if count != 0 || ty.is_some() != positional.is_some() {
            return Err(invalid("IR action arity mismatch"));
        } else if let Some((ty, arg)) = ty.zip(positional)
            && !self.matches_type(arg, types, ty)
        {
            return Err(invalid("IR action payload type mismatch"));
        }
        Ok(())
    }

    fn check_children<'a>(
        &self,
        node: &'a BlueprintNode,
        flow: &Dataflow<'_, 'a>,
        locals: &mut Vec<&'a str>,
        proof: &mut TemplateProof<'a>,
    ) -> Result<(), FretbError> {
        if node.children.is_empty() && !matches!(node.tag.as_str(), "slot" | "for") {
            return Ok(());
        }
        let instance_child = |child: &&BlueprintNode| {
            child.slot_input() || super::expand::call_instance_child(child)
        };
        let default_exports = if node.tag == "use" {
            let callee = *flow
                .templates
                .get(node.name().map_err(invalid)?)
                .ok_or_else(|| invalid("unknown IR template call"))?;
            self.check_content(
                node.children.iter().filter(instance_child),
                &Dataflow {
                    callee: Some(callee),
                    ..*flow
                },
                locals,
                proof,
            )?;
            flow.slot_signatures[&callee.span.start].get("default")
        } else {
            None
        };
        let enclosing = locals.len();
        let mut types = flow.types.clone();
        let mut private = flow.private.clone();
        let mut mutation = flow.mutation.clone();
        let mut bind = |name: &'a str, ty: Option<LinkedType>| {
            private.remove(name);
            mutation.remove(name);
            types.remove(name);
            if let Some(ty) = ty {
                types.insert(name, ty);
            }
            locals.push(name);
        };
        if let Some(exports) = default_exports {
            for (&name, ty) in exports {
                bind(name, ty.clone());
            }
        }
        match node.tag.as_str() {
            "for" => {
                let (list, item, key) = node.loop_inputs().map_err(invalid)?;
                let ty = self.direct_type(list, flow.types).and_then(|ty| {
                    LinkedType {
                        id: ty.graph.nonnull(ty.id),
                        ..ty
                    }
                    .list_item()
                });
                if let Some(ty) = &ty {
                    let row_key = self
                        .seed
                        .type_tables
                        .portable_builtin("RowKey", false)
                        .ok_or(FretbError::Unsupported)?;
                    let mut key_ty = Some(ty.clone());
                    for field in key.split('.').filter(|field| !field.is_empty()) {
                        key_ty = key_ty.and_then(|ty| ty.member(field));
                    }
                    if key_ty.is_none_or(|ty| !ty.assignable_to(&row_key)) {
                        return Err(invalid("IR loop requires a non-null RowKey"));
                    }
                }
                bind(item, ty);
            }
            "virtual-for" => {
                if let Some(name) = node.text("item") {
                    bind(name, None);
                }
            }
            "slot" => {
                let slot = node.name().map_err(invalid)?;
                if let Some(callee) = flow.callee.filter(|_| node.slot_input()) {
                    let exports = flow.slot_signatures[&callee.span.start].get(slot);
                    for entry in &*node.entries {
                        if let Some(name) = entry.field().strip_prefix("@slot-import:")
                            && exports.is_none_or(|exports| !exports.contains_key(name))
                        {
                            return Err(invalid("unknown IR slot export"));
                        }
                    }
                    if let Some(exports) = exports {
                        let mut aliases = BTreeSet::new();
                        for (&name, ty) in exports {
                            let alias = super::expand::slot_alias(Some(node), name);
                            if !aliases.insert(alias) {
                                return Err(invalid("duplicate IR slot binding"));
                            }
                            bind(alias, ty.clone());
                        }
                    }
                } else {
                    let mut exports = SlotExports::default();
                    for entry in super::expand::slot_arguments(node) {
                        if let Some(name) = crate::blueprint::use_argument(entry) {
                            let ty = self.inferred_type(entry, flow.types);
                            exports.insert(name, ty.clone());
                            bind(name, ty);
                        }
                    }
                    proof
                        .slots
                        .entry(slot)
                        .and_modify(|previous| {
                            for (name, ty) in previous.iter_mut() {
                                if exports.get(name) != Some(ty) {
                                    *ty = None;
                                }
                            }
                            for &name in exports.keys() {
                                previous.entry(name).or_insert(None);
                            }
                        })
                        .or_insert(exports);
                }
            }
            "on" => {
                let bindings: Vec<_> = super::expand::event_binders(node).collect();
                if !bindings.is_empty() {
                    let callee = flow.callee.ok_or(FretbError::Unsupported)?;
                    let declaration = template_event(callee, node.name().map_err(invalid)?)?;
                    let ty = self
                        .seed
                        .type_tables
                        .get(declaration.span)
                        .ok_or_else(|| invalid("IR event has no payload"))?;
                    for (field, name) in bindings {
                        let ty = if let Some(field) = field {
                            ty.field(field)
                                .ok_or_else(|| invalid("unknown IR event field"))?
                        } else {
                            ty.clone()
                        };
                        bind(name, Some(ty));
                    }
                }
            }
            _ => {}
        }
        if matches!(node.tag.as_str(), "for" | "virtual-for")
            && let Some(index) = node.text("@index")
        {
            let int = self
                .seed
                .type_tables
                .portable_builtin("Int", false)
                .ok_or(FretbError::Unsupported)?;
            bind(index, Some(int));
        }
        if !node.children.is_empty() {
            self.check_content(
                node.children
                    .iter()
                    .filter(|child| node.tag != "use" || !instance_child(child)),
                &Dataflow {
                    types: &types,
                    private: &private,
                    mutation: &mutation,
                    callee: None,
                    ..*flow
                },
                locals,
                proof,
            )?;
        }
        locals.truncate(enclosing);
        Ok(())
    }
}

#[derive(Default)]
struct TemplateProof<'a> {
    slots: SlotSignature<'a>,
    routes: Vec<Route>,
}

struct Dataflow<'scope, 'source> {
    types: &'scope PathTypes<'source>,
    private: &'scope BTreeSet<&'source str>,
    actions: &'scope ActionTypes<'source>,
    mutation: &'scope BTreeMap<&'source str, &'static str>,
    templates: &'scope BTreeMap<&'source str, &'source BlueprintNode>,
    slot_signatures: &'scope BTreeMap<usize, SlotSignature<'source>>,
    owner: &'source BlueprintNode,
    callee: Option<&'source BlueprintNode>,
}

fn template_order<'a>(
    templates: &BTreeMap<&'a str, &'a BlueprintNode>,
) -> Result<Vec<&'a BlueprintNode>, FretbError> {
    let mut ordered = Vec::with_capacity(templates.len());
    let mut active = BTreeSet::new();
    let mut checked = BTreeSet::new();
    for &template in templates.values() {
        let mut pending = vec![(template, false)];
        while let Some((template, visited)) = pending.pop() {
            let site = template.span.start;
            if visited {
                active.remove(&site);
                checked.insert(site);
                ordered.push(template);
            } else if !checked.contains(&site) {
                if !active.insert(site) {
                    return Err(invalid("IR template call cycle"));
                }
                pending.push((template, true));
                let mut blocks = vec![template.children.as_slice()];
                while let Some(nodes) = blocks.pop() {
                    for node in nodes {
                        if node.tag == "use" {
                            let callee = templates
                                .get(node.name().map_err(invalid)?)
                                .ok_or_else(|| invalid("unknown IR template call"))?;
                            pending.push((*callee, false));
                        }
                        if !node.children.is_empty() {
                            blocks.push(&node.children);
                        }
                    }
                }
            }
        }
    }
    Ok(ordered)
}

fn path_type(types: &PathTypes<'_>, name: &str) -> Option<LinkedType> {
    if let Some(ty) = types.get(name) {
        return Some(ty.clone());
    }
    let (head, fields) = name.split_once('.')?;
    fields
        .split('.')
        .try_fold(types.get(head)?.clone(), |ty, field| ty.member(field))
}

fn template_event<'a>(
    template: &'a BlueprintNode,
    name: &str,
) -> Result<&'a BlueprintNode, FretbError> {
    template
        .children
        .iter()
        .find(|node| node.tag == "event" && node.name().ok() == Some(name))
        .ok_or_else(|| invalid("unknown IR template event"))
}

fn route_type(base: &LinkedType, channel: Option<VectorChannel>) -> Result<ExprType, FretbError> {
    use crate::ValueKind::*;

    let Some(channel) = channel else {
        return base.graph.expr_type(base.id).ok_or(FretbError::Unsupported);
    };
    let width = match base.storage().0 {
        Some(Vec2) => 2,
        Some(Vec3) => 3,
        Some(Vec4) => 4,
        _ => 0,
    };
    if channel.index() >= width {
        return Err(invalid("IR route channel is outside the declared vector"));
    }
    Ok(ExprType::new(F64, false))
}

fn type_accepts(expected: ExprType, actual: ExprType) -> bool {
    expected.nullable && actual.kind == crate::ValueKind::Null
        || expected.kind == actual.kind && (expected.nullable || !actual.nullable)
}

mod binary {
    //! Positional encoding of the IR schema's Serde fields and enum indices.
    //! Use a new schema version if field or variant order changes.
    //! Integers use unsigned LEB128 with zigzag encoding for signed values. Floats
    //! use finite IEEE bits in little-endian order. Variable collections carry an
    //! item count, and maps use ordered UTF-8 keys. Each collection item consumes
    //! at least one byte in this schema.

    use serde::{Deserialize, Serialize, de, ser};

    use super::{FretbError, MAX_PAYLOAD};

    const MAX_DEPTH: usize = 128;
    const MAX_ITEMS: usize = MAX_PAYLOAD / 8;

    #[derive(Debug, thiserror::Error)]
    #[error("invalid FRETB2 record")]
    pub(super) struct Error;

    impl ser::Error for Error {
        fn custom<T: std::fmt::Display>(_: T) -> Self {
            Self
        }
    }

    impl de::Error for Error {
        fn custom<T: std::fmt::Display>(_: T) -> Self {
            Self
        }
    }

    impl From<Error> for FretbError {
        fn from(_: Error) -> Self {
            Self::Container
        }
    }

    type Result<T> = std::result::Result<T, Error>;

    pub(super) struct Budget(usize);

    impl Default for Budget {
        fn default() -> Self {
            Self(MAX_ITEMS)
        }
    }

    impl Budget {
        fn spend(&mut self, count: usize) -> Result<()> {
            self.0 = self.0.checked_sub(count).ok_or(Error)?;
            Ok(())
        }
    }

    pub(super) struct Input<'de>(&'de [u8]);

    impl<'de> Input<'de> {
        pub(super) fn new(bytes: &'de [u8]) -> Self {
            Self(bytes)
        }

        pub(super) fn remaining(&self) -> &'de [u8] {
            self.0
        }

        pub(super) fn take(&mut self, len: usize) -> Result<&'de [u8]> {
            let (prefix, remaining) = self.0.split_at_checked(len).ok_or(Error)?;
            self.0 = remaining;
            Ok(prefix)
        }

        fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
            self.take(N)?.try_into().map_err(|_| Error)
        }

        pub(super) fn word(&mut self) -> Result<u32> {
            Ok(u32::from_le_bytes(self.fixed()?))
        }

        pub(super) fn section(&mut self) -> Result<&'de [u8]> {
            let len = self.word()? as usize;
            self.take(len)
        }

        fn uint(&mut self) -> Result<u64> {
            let mut value = 0;
            for shift in (0..=63).step_by(7) {
                let [byte] = self.fixed()?;
                if shift == 63 && byte > 1 {
                    return Err(Error);
                }
                value |= u64::from(byte & 0x7f) << shift;
                if byte < 0x80 {
                    return if shift == 0 || byte != 0 {
                        Ok(value)
                    } else {
                        Err(Error)
                    };
                }
            }
            Err(Error)
        }

        fn len(&mut self) -> Result<usize> {
            let len = usize::try_from(self.uint()?).map_err(|_| Error)?;
            if len > self.0.len() {
                return Err(Error);
            }
            Ok(len)
        }

        pub(super) fn text(&mut self) -> Result<&'de str> {
            let len = self.len()?;
            std::str::from_utf8(self.take(len)?).map_err(|_| Error)
        }
    }

    fn write_uint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push(value as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    pub(super) fn write_text(out: &mut Vec<u8>, text: &str) {
        write_uint(out, text.len() as u64);
        out.extend_from_slice(text.as_bytes());
    }

    pub(super) fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        encode_into(&mut bytes, value, &mut Budget::default())?;
        Ok(bytes)
    }

    pub(super) fn encode_into(
        bytes: &mut Vec<u8>,
        value: &impl Serialize,
        budget: &mut Budget,
    ) -> Result<()> {
        value.serialize(Encoder {
            bytes,
            budget,
            depth: 0,
        })?;
        if bytes.len() > MAX_PAYLOAD {
            return Err(Error);
        }
        Ok(())
    }

    pub(super) fn decode<'de, T: Deserialize<'de>>(
        bytes: &'de [u8],
        budget: &mut Budget,
    ) -> Result<T> {
        let mut input = Input::new(bytes);
        let value = T::deserialize(Decoder {
            input: &mut input,
            budget,
            depth: 0,
        })?;
        if !input.remaining().is_empty() {
            return Err(Error);
        }
        Ok(value)
    }

    struct Encoder<'a> {
        bytes: &'a mut Vec<u8>,
        budget: &'a mut Budget,
        depth: usize,
    }

    impl Encoder<'_> {
        fn value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
            if self.depth == MAX_DEPTH {
                return Err(Error);
            }
            value.serialize(Encoder {
                bytes: self.bytes,
                budget: self.budget,
                depth: self.depth + 1,
            })
        }
    }

    macro_rules! encode_ints {
        ($($method:ident($kind:ty) => $wide:ident),+ $(,)?) => {
            $(fn $method(self, value: $kind) -> Result<()> {
                self.$wide(value.into())
            })+
        };
    }

    impl ser::Serializer for Encoder<'_> {
        type Ok = ();
        type Error = Error;
        type SerializeSeq = Self;
        type SerializeTuple = Self;
        type SerializeTupleStruct = Self;
        type SerializeTupleVariant = Self;
        type SerializeMap = Self;
        type SerializeStruct = Self;
        type SerializeStructVariant = Self;

        encode_ints! {
            serialize_u8(u8) => serialize_u64,
            serialize_u16(u16) => serialize_u64,
            serialize_u32(u32) => serialize_u64,
            serialize_i8(i8) => serialize_i64,
            serialize_i16(i16) => serialize_i64,
            serialize_i32(i32) => serialize_i64,
        }

        fn serialize_u64(self, value: u64) -> Result<()> {
            write_uint(self.bytes, value);
            Ok(())
        }

        fn serialize_i64(self, value: i64) -> Result<()> {
            self.serialize_u64(((value << 1) ^ (value >> 63)) as u64)
        }

        fn serialize_f32(self, value: f32) -> Result<()> {
            if !value.is_finite() {
                return Err(Error);
            }
            self.bytes.extend(value.to_le_bytes());
            Ok(())
        }

        fn serialize_f64(self, value: f64) -> Result<()> {
            if !value.is_finite() {
                return Err(Error);
            }
            self.bytes.extend(value.to_le_bytes());
            Ok(())
        }

        fn serialize_bool(self, value: bool) -> Result<()> {
            self.bytes.push(u8::from(value));
            Ok(())
        }

        fn serialize_char(self, value: char) -> Result<()> {
            self.serialize_str(value.encode_utf8(&mut [0; 4]))
        }

        fn serialize_str(self, value: &str) -> Result<()> {
            self.serialize_bytes(value.as_bytes())
        }

        fn serialize_bytes(self, value: &[u8]) -> Result<()> {
            if value.len() > MAX_PAYLOAD.saturating_sub(self.bytes.len()) {
                return Err(Error);
            }
            write_uint(self.bytes, value.len() as u64);
            self.bytes.extend_from_slice(value);
            Ok(())
        }

        fn serialize_none(self) -> Result<()> {
            self.serialize_bool(false)
        }

        fn serialize_some<T: Serialize + ?Sized>(mut self, value: &T) -> Result<()> {
            self.bytes.push(1);
            self.value(value)
        }

        fn serialize_unit(self) -> Result<()> {
            Ok(())
        }

        fn serialize_unit_struct(self, _: &'static str) -> Result<()> {
            self.serialize_unit()
        }

        fn serialize_unit_variant(
            self,
            _: &'static str,
            index: u32,
            _: &'static str,
        ) -> Result<()> {
            self.serialize_u32(index)
        }

        fn serialize_newtype_struct<T: Serialize + ?Sized>(
            mut self,
            _: &'static str,
            value: &T,
        ) -> Result<()> {
            self.value(value)
        }

        fn serialize_newtype_variant<T: Serialize + ?Sized>(
            mut self,
            _: &'static str,
            index: u32,
            _: &'static str,
            value: &T,
        ) -> Result<()> {
            write_uint(self.bytes, index.into());
            self.value(value)
        }

        fn serialize_seq(self, len: Option<usize>) -> Result<Self> {
            let len = len.ok_or(Error)?;
            self.budget.spend(len)?;
            write_uint(self.bytes, len as u64);
            Ok(self)
        }

        fn serialize_tuple(self, _: usize) -> Result<Self> {
            Ok(self)
        }

        fn serialize_tuple_struct(self, _: &'static str, len: usize) -> Result<Self> {
            self.serialize_tuple(len)
        }

        fn serialize_tuple_variant(
            self,
            _: &'static str,
            index: u32,
            _: &'static str,
            len: usize,
        ) -> Result<Self> {
            write_uint(self.bytes, index.into());
            self.serialize_tuple(len)
        }

        fn serialize_map(self, len: Option<usize>) -> Result<Self> {
            self.serialize_seq(len)
        }

        fn serialize_struct(self, _: &'static str, len: usize) -> Result<Self> {
            self.serialize_tuple(len)
        }

        fn serialize_struct_variant(
            self,
            name: &'static str,
            index: u32,
            variant: &'static str,
            len: usize,
        ) -> Result<Self> {
            self.serialize_tuple_variant(name, index, variant, len)
        }

        fn is_human_readable(&self) -> bool {
            false
        }
    }

    macro_rules! fields {
        ($($trait:ident::$method:ident $([$name:ty])?),+ $(,)?) => {
            $(impl ser::$trait for Encoder<'_> {
                type Ok = ();
                type Error = Error;

                fn $method<T: Serialize + ?Sized>(&mut self, $(_: $name,)? value: &T) -> Result<()> {
                    self.value(value)
                }

                fn end(self) -> Result<()> {
                    Ok(())
                }
            })+
        };
    }

    fields! {
        SerializeSeq::serialize_element,
        SerializeTuple::serialize_element,
        SerializeTupleStruct::serialize_field,
        SerializeTupleVariant::serialize_field,
        SerializeStruct::serialize_field[&'static str],
        SerializeStructVariant::serialize_field[&'static str],
    }

    impl ser::SerializeMap for Encoder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<()> {
            self.value(key)
        }

        fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
            self.value(value)
        }

        fn end(self) -> Result<()> {
            Ok(())
        }
    }

    struct Decoder<'a, 'de> {
        input: &'a mut Input<'de>,
        budget: &'a mut Budget,
        depth: usize,
    }

    impl<'de> Decoder<'_, 'de> {
        fn child(&mut self) -> Result<Decoder<'_, 'de>> {
            if self.depth == MAX_DEPTH {
                return Err(Error);
            }
            Ok(Decoder {
                input: self.input,
                budget: self.budget,
                depth: self.depth + 1,
            })
        }

        fn count(&mut self) -> Result<usize> {
            let len = self.input.len()?;
            self.budget.spend(len)?;
            Ok(len)
        }
    }

    macro_rules! decode_ints {
        ($($method:ident => $wide:ident),+ $(,)?) => {
            $(fn $method<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
                self.$wide(visitor)
            })+
        };
    }

    impl<'de> de::Deserializer<'de> for Decoder<'_, 'de> {
        type Error = Error;

        decode_ints! {
            deserialize_u8 => deserialize_u64,
            deserialize_u16 => deserialize_u64,
            deserialize_u32 => deserialize_u64,
            deserialize_i8 => deserialize_i64,
            deserialize_i16 => deserialize_i64,
            deserialize_i32 => deserialize_i64,
        }

        fn deserialize_any<V: de::Visitor<'de>>(self, _: V) -> Result<V::Value> {
            Err(Error)
        }

        serde::forward_to_deserialize_any! { identifier ignored_any }

        fn deserialize_u64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            visitor.visit_u64(self.input.uint()?)
        }

        fn deserialize_i64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            let value = self.input.uint()?;
            visitor.visit_i64((value >> 1) as i64 ^ -((value & 1) as i64))
        }

        fn deserialize_f32<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            let value = f32::from_le_bytes(self.input.fixed()?);
            if !value.is_finite() {
                return Err(Error);
            }
            visitor.visit_f32(value)
        }

        fn deserialize_f64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            let value = f64::from_le_bytes(self.input.fixed()?);
            if !value.is_finite() {
                return Err(Error);
            }
            visitor.visit_f64(value)
        }

        fn deserialize_bool<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            match self.input.fixed()? {
                [0] => visitor.visit_bool(false),
                [1] => visitor.visit_bool(true),
                _ => Err(Error),
            }
        }

        fn deserialize_char<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            let mut chars = self.input.text()?.chars();
            match (chars.next(), chars.next()) {
                (Some(value), None) => visitor.visit_char(value),
                _ => Err(Error),
            }
        }

        fn deserialize_str<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            visitor.visit_borrowed_str(self.input.text()?)
        }

        fn deserialize_string<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            self.deserialize_str(visitor)
        }

        fn deserialize_bytes<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            let len = self.input.len()?;
            visitor.visit_borrowed_bytes(self.input.take(len)?)
        }

        fn deserialize_byte_buf<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            self.deserialize_bytes(visitor)
        }

        fn deserialize_option<V: de::Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
            match self.input.fixed()? {
                [0] => visitor.visit_none(),
                [1] => visitor.visit_some(self.child()?),
                _ => Err(Error),
            }
        }

        fn deserialize_unit<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            visitor.visit_unit()
        }

        fn deserialize_unit_struct<V: de::Visitor<'de>>(
            self,
            _: &'static str,
            visitor: V,
        ) -> Result<V::Value> {
            self.deserialize_unit(visitor)
        }

        fn deserialize_newtype_struct<V: de::Visitor<'de>>(
            mut self,
            _: &'static str,
            visitor: V,
        ) -> Result<V::Value> {
            visitor.visit_newtype_struct(self.child()?)
        }

        fn deserialize_seq<V: de::Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
            let len = self.count()?;
            self.deserialize_tuple(len, visitor)
        }

        fn deserialize_tuple<V: de::Visitor<'de>>(
            self,
            len: usize,
            visitor: V,
        ) -> Result<V::Value> {
            let mut fields = Fields {
                decoder: self,
                left: len,
                previous_key: None,
            };
            let value = visitor.visit_seq(&mut fields)?;
            if fields.left != 0 {
                return Err(Error);
            }
            Ok(value)
        }

        fn deserialize_tuple_struct<V: de::Visitor<'de>>(
            self,
            _: &'static str,
            len: usize,
            visitor: V,
        ) -> Result<V::Value> {
            self.deserialize_tuple(len, visitor)
        }

        fn deserialize_map<V: de::Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
            let len = self.count()?;
            let mut fields = Fields {
                decoder: self,
                left: len,
                previous_key: None,
            };
            let value = visitor.visit_map(&mut fields)?;
            if fields.left != 0 {
                return Err(Error);
            }
            Ok(value)
        }

        fn deserialize_struct<V: de::Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value> {
            self.deserialize_tuple(fields.len(), visitor)
        }

        fn deserialize_enum<V: de::Visitor<'de>>(
            self,
            _: &'static str,
            variants: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value> {
            let index = u32::try_from(self.input.uint()?).map_err(|_| Error)?;
            if index as usize >= variants.len() {
                return Err(Error);
            }
            visitor.visit_enum(Variant {
                decoder: self,
                index,
            })
        }

        fn is_human_readable(&self) -> bool {
            false
        }
    }

    struct Fields<'a, 'de> {
        decoder: Decoder<'a, 'de>,
        left: usize,
        previous_key: Option<&'de str>,
    }

    impl<'de> de::SeqAccess<'de> for Fields<'_, 'de> {
        type Error = Error;

        fn next_element_seed<T: de::DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Result<Option<T::Value>> {
            if self.left == 0 {
                return Ok(None);
            }
            self.left -= 1;
            seed.deserialize(self.decoder.child()?).map(Some)
        }
    }

    impl<'de> de::MapAccess<'de> for Fields<'_, 'de> {
        type Error = Error;

        fn next_key_seed<K: de::DeserializeSeed<'de>>(
            &mut self,
            seed: K,
        ) -> Result<Option<K::Value>> {
            if self.left == 0 {
                return Ok(None);
            }
            self.left -= 1;
            let key = self.decoder.input.text()?;
            if self.previous_key.is_some_and(|previous| previous >= key) {
                return Err(Error);
            }
            self.previous_key = Some(key);
            seed.deserialize(de::value::BorrowedStrDeserializer::new(key))
                .map(Some)
        }

        fn next_value_seed<V: de::DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
            seed.deserialize(self.decoder.child()?)
        }
    }

    struct Variant<'a, 'de> {
        decoder: Decoder<'a, 'de>,
        index: u32,
    }

    impl<'a, 'de> de::EnumAccess<'de> for Variant<'a, 'de> {
        type Error = Error;
        type Variant = Decoder<'a, 'de>;

        fn variant_seed<V: de::DeserializeSeed<'de>>(
            self,
            seed: V,
        ) -> Result<(V::Value, Self::Variant)> {
            let index = seed.deserialize(de::value::U32Deserializer::new(self.index))?;
            Ok((index, self.decoder))
        }
    }

    impl<'de> de::VariantAccess<'de> for Decoder<'_, 'de> {
        type Error = Error;

        fn unit_variant(self) -> Result<()> {
            Ok(())
        }

        fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(
            mut self,
            seed: T,
        ) -> Result<T::Value> {
            seed.deserialize(self.child()?)
        }

        fn tuple_variant<V: de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value> {
            de::Deserializer::deserialize_tuple(self, len, visitor)
        }

        fn struct_variant<V: de::Visitor<'de>>(
            self,
            fields: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value> {
            self.tuple_variant(fields.len(), visitor)
        }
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
        container(LEGACY_MAGIC, LEGACY_VERSION, &payload).unwrap()
    }

    fn screens(count: usize, buttons: usize) -> (CompiledIr, DebugMap, EngineSchemaManifest) {
        use std::fmt::Write as _;

        let mut source = String::from("@fret(1)\nextern count: Int\naction apply(Int)\n");
        for screen in 0..count {
            writeln!(source, "template Screen{screen} {{ box {{").unwrap();
            for button in 0..buttons {
                writeln!(source, "button {{ key: \"step{button}\"; value: f\"Step {{count}}\"; width: 120px; on click => emit apply(count + 1); }}").unwrap();
            }
            source.push_str("} }\n");
        }
        let module = parse_blueprint(&source).unwrap().compile(&[]).unwrap();
        let (ir, debug) = module.compiled_ir().unwrap();
        (ir, debug, manifest(&module))
    }

    #[test]
    fn compact_binary_ships_multiple_screens_and_decodes_the_named_span() {
        let (ir, _, manifest) = screens(8, 10);
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let legacy = ir.to_fretb_v1(&manifest, &[]).unwrap();
        assert!(bytes.starts_with(MAGIC));
        assert_eq!(bytes, ir.to_fretb(&manifest, &[]).unwrap());
        assert!(
            bytes.len() * 2 < legacy.len(),
            "FRETB2: {} B, FRETB1: {} B",
            bytes.len(),
            legacy.len()
        );
        let archive = FretbArchive::open(&bytes).unwrap();
        let indexed = archive.templates().collect::<Vec<_>>();
        assert_eq!(indexed.len(), 8);
        let mut end = HEADER_BYTES;
        for (screen, template) in indexed.into_iter().enumerate() {
            let name = format!("Screen{screen}");
            assert_eq!(template.name(), name);
            let span = template.byte_span();
            assert!(span.start >= end && !span.is_empty());
            end = span.end;
            let mut record = binary::Input::new(bytes.get(span).unwrap());
            assert_eq!(
                record.word().unwrap() as usize,
                record.remaining().len() + 4
            );
            assert_eq!(record.text().unwrap(), name);
            let decoded = archive.decode_template(&name).unwrap().unwrap();
            assert_eq!(
                decoded.declarations,
                ir.declarations[screen + 2..screen + 3]
            );
        }
        assert_eq!(end, bytes.len());
        assert_eq!(archive.decode_template("missing").unwrap(), None);
        for bytes in [&bytes, &legacy] {
            let program =
                CompiledIr::load_fretb(bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
                    .unwrap();
            assert!(program.is_entry_template("Screen7"));
        }
    }

    #[test]
    fn inspection_defers_template_bodies_and_execution_checks_every_template() {
        let (ir, _, manifest) = screens(2, 1);
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let archive = FretbArchive::open(&bytes).unwrap();
        let mut pinned_wrong = manifest.clone();
        pinned_wrong.reflection = "1".repeat(64);
        assert!(matches!(
            archive.load_entry(
                "Screen0",
                &pinned_wrong,
                &[],
                &SandboxPolicy::trusted(),
                None
            ),
            Err(FretbError::Manifest)
        ));

        let last = archive.templates().last().unwrap().byte_span().end - 1;
        let mut corrupt = bytes;
        corrupt[last] = 2;
        assert!(matches!(
            FretbArchive::open(&corrupt),
            Err(FretbError::Digest)
        ));
        let rehashed = container(MAGIC, CONTAINER_VERSION, &corrupt[HEADER_BYTES..]).unwrap();
        let archive = FretbArchive::open(&rehashed).unwrap();
        assert!(archive.decode_template("Screen0").unwrap().is_some());
        assert!(matches!(
            archive.decode_template("Screen1"),
            Err(FretbError::Container)
        ));
        assert!(matches!(
            archive.load_entry("Screen0", &manifest, &[], &SandboxPolicy::trusted(), None),
            Err(FretbError::Container)
        ));
    }

    #[test]
    fn selected_entry_load_checks_all_grants_and_supports_mounts_on_demand() {
        let module = parse_blueprint(
            r#"@fret(1)
action apply(Int)
template First { box { key: "safe" } }
template Second { button { key: "restricted"; on click => emit apply(1); } }
"#,
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let manifest = manifest(&module);
        let (ir, _) = module.compiled_ir().unwrap();
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let archive = FretbArchive::open(&bytes).unwrap();
        let namespace = MountId("mod.screens".into());
        let restricted = SandboxPolicy::for_mount(namespace.clone());
        let denied = archive.entry_loader(&manifest, &[], &restricted, Some(&namespace));
        assert!(denied("missing").unwrap().is_none());
        assert!(
            matches!(denied("First"), Err(FretbError::Invalid(message)) if message.contains("action is not allowed"))
        );
        let mut policy = restricted.clone();
        policy.allow_action(
            namespace.qualify("apply"),
            crate::ActionPermission::default(),
        );
        let load = archive.entry_loader(&manifest, &[], &policy, Some(&namespace));
        let program = load("First").unwrap().unwrap();
        assert!(Arc::ptr_eq(&program, &load("Second").unwrap().unwrap()));
        assert!(matches!(denied("First"), Err(FretbError::Invalid(_))));
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        assert!(
            program
                .mount(&mut tree, &mut store, "First", MountOptions::default())
                .is_err()
        );
        assert!(tree.is_empty());
        for (entry, key, other_key) in [
            ("First", "safe", "restricted"),
            ("Second", "restricted", "safe"),
        ] {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mount = program
                .mount(
                    &mut tree,
                    &mut store,
                    entry,
                    MountOptions {
                        namespace: Some(namespace.clone()),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(Arc::ptr_eq(&program, mount.module()));
            assert!(tree.find_by_key(mount.root(), key).is_some());
            assert!(tree.find_by_key(mount.root(), other_key).is_none());
        }
    }

    #[test]
    fn rehashed_binary_proof_is_independently_rebuilt() {
        let (module, manifest) = fixture();
        let (ir, _) = module.compiled_ir().unwrap();
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let payload = &bytes[HEADER_BYTES..];
        let mut header = binary::Input::new(payload);
        let wire = header.section().unwrap();
        assert!(!wire.is_empty());
        let rest = header.remaining();
        let mut proof: Proof = binary::decode(wire, &mut binary::Budget::default()).unwrap();
        assert!(proof.expression_ops > 0);
        proof.expression_ops -= 1;
        let rebuild = |proof: &[u8]| {
            let mut changed = Vec::new();
            changed.extend((proof.len() as u32).to_le_bytes());
            changed.extend_from_slice(proof);
            changed.extend_from_slice(rest);
            container(MAGIC, CONTAINER_VERSION, &changed).unwrap()
        };
        let malformed = rebuild(&wire[..wire.len() - 1]);
        assert!(matches!(
            FretbArchive::open(&malformed),
            Err(FretbError::Container)
        ));
        let forged = rebuild(&binary::encode(&proof).unwrap());
        let archive = FretbArchive::open(&forged).unwrap();
        assert!(archive.decode_template("Main").unwrap().is_some());
        assert!(matches!(
            archive.load_entry("Main", &manifest, &[], &SandboxPolicy::trusted(), None),
            Err(FretbError::Proof)
        ));
    }

    #[test]
    fn rehashed_table_must_cover_the_record_frames_exactly() {
        let (ir, _, manifest) = screens(2, 1);
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let payload = &bytes[HEADER_BYTES..];
        let mut header = binary::Input::new(payload);
        header.section().unwrap();
        header.take(DIGEST_BYTES).unwrap();
        let toc = header.section().unwrap();
        let start = payload.len() - header.remaining().len() - toc.len();
        let mut entries = binary::Input::new(toc);
        for _ in 0..2 {
            entries.word().unwrap();
            entries.word().unwrap();
            assert!(entries.text().unwrap().is_empty());
        }
        let first_template = start + toc.len() - entries.remaining().len();
        let template_offset = entries.word().unwrap() as usize;
        let template_size = entries.word().unwrap() as usize;
        assert_eq!(entries.text().unwrap(), "Screen0");

        for (offset, replacement) in [
            (start, 1),
            (first_template, template_offset as u32 - 1),
            (first_template + 4, 0),
            (first_template + 4, template_size as u32 - 1),
            (first_template + 4, u32::MAX),
        ] {
            let mut changed = payload.to_vec();
            changed[offset..offset + 4].copy_from_slice(&replacement.to_le_bytes());
            let rehashed = container(MAGIC, CONTAINER_VERSION, &changed).unwrap();
            assert!(matches!(
                FretbArchive::open(&rehashed),
                Err(FretbError::Container)
            ));
        }
        let index_name_end = first_template + 8 + "Screen0".len();
        let frame_start = payload.len() - header.remaining().len() + template_offset;
        let frame_name_end = frame_start + 4 + "Screen0".len();
        let mut wrong_name = payload.to_vec();
        wrong_name[index_name_end] = b'1';
        let rehashed = container(MAGIC, CONTAINER_VERSION, &wrong_name).unwrap();
        assert!(matches!(
            FretbArchive::open(&rehashed),
            Err(FretbError::Container)
        ));
        wrong_name[frame_name_end] = b'1';
        let duplicate = container(MAGIC, CONTAINER_VERSION, &wrong_name).unwrap();
        assert!(matches!(
            FretbArchive::open(&duplicate),
            Err(FretbError::Container)
        ));
        let mut trailing = payload.to_vec();
        trailing.push(0);
        for changed in [&payload[..payload.len() - 1], trailing.as_slice()] {
            let rehashed = container(MAGIC, CONTAINER_VERSION, changed).unwrap();
            assert!(matches!(
                FretbArchive::open(&rehashed),
                Err(FretbError::Container)
            ));
        }
    }

    #[test]
    fn fretsym_round_trips_sites_and_checks_asset_and_span_bounds() {
        let (module, manifest) = fixture();
        let (ir, debug) = module.compiled_ir().unwrap();
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let sidecar = debug.to_fretsym(&bytes).unwrap();
        let read = |sidecar: &[u8]| DebugMap::from_fretsym(sidecar, &bytes);
        let decoded = read(&sidecar).unwrap();
        assert!(sidecar.starts_with(SYMBOL_MAGIC));
        assert_eq!(decoded, debug);
        assert_eq!(decoded.source_span(0), debug.source_span(0));
        assert!(decoded.source_span(u32::MAX).is_none());
        let program =
            CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
                .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let count = store.path("count");
        assert!(store.set(count, 9_i64.into()));
        let mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "apply").unwrap();
        let site = mount.source_span(node).unwrap().start as u32;
        let authored_button = module
            .documents()
            .declarations("template")
            .next()
            .unwrap()
            .children[0]
            .span;
        assert_eq!(decoded.source_span(site), Some(authored_button));

        let mut other_manifest = manifest.clone();
        other_manifest.reflection = "1".repeat(64);
        let other_asset = ir.to_fretb(&other_manifest, &[]).unwrap();
        assert_eq!(bytes.len(), other_asset.len());
        assert!(matches!(
            DebugMap::from_fretsym(&sidecar, &other_asset),
            Err(FretbError::Digest)
        ));

        let mut corrupt = sidecar;
        let first_start = HEADER_BYTES + SYMBOL_BINDING_BYTES + 4;
        corrupt[first_start..first_start + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(read(&corrupt), Err(FretbError::Digest)));
        let payload = &corrupt[HEADER_BYTES..];
        let rehashed = container(SYMBOL_MAGIC, SYMBOL_VERSION, payload).unwrap();
        assert!(matches!(read(&rehashed), Err(FretbError::Container)));
        let truncated =
            container(SYMBOL_MAGIC, SYMBOL_VERSION, &payload[..payload.len() - 1]).unwrap();
        assert!(matches!(read(&truncated), Err(FretbError::Container)));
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
        let (ir, _) = module.compiled_ir().unwrap();
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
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

        let legacy = ir.to_fretb_v1(&manifest, &[]).unwrap();
        for strip_annotation in [false, true] {
            let tampered = change_payload(&legacy, |payload| {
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
            .to_fretb_v1(&manifest, &tags)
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
        let (ir, _) = module.compiled_ir().unwrap();
        let bytes = ir.to_fretb_v1(&manifest, &[]).unwrap();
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
        let encoded = binary::encode(&values).unwrap();
        let decoded =
            binary::decode::<[UiValue; 4]>(&encoded, &mut binary::Budget::default()).unwrap();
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
        let (ir, _) = parse_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .compiled_ir()
            .unwrap();
        let bytes = ir.to_fretb(&manifest, &[]).unwrap();
        let load = |bytes: &[u8]| {
            CompiledIr::load_fretb(bytes, &manifest, &[], &SandboxPolicy::trusted(), None)
        };
        assert!(load(&bytes).is_ok());
        let legacy = ir.to_fretb_v1(&manifest, &[]).unwrap();
        let change_channel = |channel| {
            change_payload(&legacy, |payload| {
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
