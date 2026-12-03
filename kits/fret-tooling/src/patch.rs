//! Versioned, in-memory planning of typed edits to authored `.fret` files.

mod edit;
mod encode;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use fret_data::asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint};
use fret_data::schema::canonical_property;
use fret_data::{
    BlueprintDraft, BlueprintEntry, BlueprintError, BlueprintNode, NodeAddress, PatchOp, PropExpr,
    SourceSnapshot, SourceSpan, UiBlueprint, UiValue,
};

use crate::{EditError, Source, sha256};
use edit::FileEdits;

/// A validated source overlay for one baseline. Only changed sources are listed.
#[derive(Debug)]
pub struct PatchPlan {
    pub baseline: String,
    pub sources: BTreeMap<String, Source>,
    draft: BlueprintDraft,
}

impl PatchPlan {
    /// The candidate reparsed from the overlay. Mount it with the caller's policy and tags.
    pub fn draft(&self) -> &BlueprintDraft {
        &self.draft
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PatchError {
    #[error("patch planning requires a blueprint loaded with its source snapshots")]
    MissingSnapshots,
    #[error("inconsistent source snapshot for file ID {0}")]
    InvalidSnapshot(u32),
    #[error("the blueprint differs from its authored source snapshots")]
    UnauthoredBlueprint,
    #[error("stale patch baseline: expected {expected}, found {actual}")]
    Stale { expected: String, actual: String },
    #[error("unknown patch target {0}")]
    UnknownTarget(String),
    #[error("ambiguous patch target {0}")]
    AmbiguousTarget(String),
    #[error("source `{0}` is outside the writable scope")]
    ReadOnly(String),
    #[error("source `{uri}` has a disk path alias `{alias}`; edit a source with a unique URI")]
    AliasedSource { uri: String, alias: String },
    #[error("conflicting patch operations at {0:?}")]
    Conflict(SourceSpan),
    #[error("{0}")]
    Unsupported(String),
    #[error("invalid source span {0:?}")]
    InvalidSpan(SourceSpan),
    #[error("invalid edits to `{uri}`: {error}")]
    InvalidEdits {
        uri: String,
        #[source]
        error: EditError,
    },
    #[error("could not load `{0}` from the in-memory source overlay")]
    InvalidOverlay(String),
    #[error("candidate does not reproduce the typed edit in source projection `{0}`")]
    MeaningChanged(String),
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
}

/// Content version of the entry and every loaded import projection.
///
/// Provider revision counters can be process-local. The token pins the actual bytes along with
/// their logical URI, projection order, namespace and package resolution context.
pub fn baseline_version(blueprint: &UiBlueprint) -> String {
    fn field(output: &mut Vec<u8>, bytes: &[u8]) {
        output.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        output.extend_from_slice(bytes);
    }

    let mut input = b"fret-patch-baseline-v1".to_vec();
    let mut hashes = HashMap::new();
    input.extend_from_slice(&(blueprint.dependencies.len() as u64).to_le_bytes());
    for dependency in &blueprint.dependencies {
        input.extend_from_slice(&dependency.file_id.to_le_bytes());
        field(&mut input, dependency.uri.as_str().as_bytes());
        field(&mut input, dependency.namespace.as_bytes());
        if let Some(snapshot) = blueprint.source_snapshot(dependency.file_id) {
            let hash = hashes
                .entry(std::ptr::from_ref(snapshot))
                .or_insert_with(|| sha256(snapshot.bytes()));
            field(&mut input, hash.as_bytes());
        } else {
            field(&mut input, b"");
        }
    }
    for root in blueprint.package_roots.iter() {
        field(&mut input, root.as_bytes());
    }
    sha256(&input)
}

/// Plans a patch against the supplied authored snapshot. Addresses are resolved on this baseline.
///
/// `writable` receives the canonical URI of each targeted source. A shared source can have
/// several import projections. Reparse checks that the physical edits match the batch in each
/// projection. The caller can then validate or mount the candidate with its own sandbox and tags.
pub fn plan_patch(
    blueprint: &UiBlueprint,
    ops: &[PatchOp],
    writable: impl Fn(&str) -> bool,
) -> Result<PatchPlan, PatchError> {
    plan_patch_in_scope(blueprint, ops, writable_scope(writable))
}

/// Plans edits with a caller-defined source scope. Disk-backed callers can reject
/// multiple logical URIs for one physical source here, before generating an overlay.
pub fn plan_patch_in_scope(
    blueprint: &UiBlueprint,
    ops: &[PatchOp],
    scope: impl Fn(&str) -> Result<(), PatchError>,
) -> Result<PatchPlan, PatchError> {
    plan(blueprint, baseline_version(blueprint), ops, scope)
}

/// Checks the preview baseline before resolving any write targets or producing an overlay.
pub fn plan_patch_at_version(
    blueprint: &UiBlueprint,
    expected: &str,
    ops: &[PatchOp],
    writable: impl Fn(&str) -> bool,
) -> Result<PatchPlan, PatchError> {
    let actual = baseline_version(blueprint);
    if actual != expected {
        return Err(PatchError::Stale {
            expected: expected.to_owned(),
            actual,
        });
    }
    plan(blueprint, actual, ops, writable_scope(writable))
}

fn writable_scope(writable: impl Fn(&str) -> bool) -> impl Fn(&str) -> Result<(), PatchError> {
    move |uri| {
        writable(uri)
            .then_some(())
            .ok_or_else(|| PatchError::ReadOnly(uri.to_owned()))
    }
}

type Changes = HashMap<SourceSpan, Change>;

enum Change {
    Amend {
        props: Vec<BlueprintEntry>,
        children: Vec<BlueprintNode>,
    },
    Replace(Option<BlueprintNode>),
    Definition {
        tag: &'static str,
        value: PropExpr,
    },
}

fn plan(
    blueprint: &UiBlueprint,
    baseline: String,
    ops: &[PatchOp],
    scope: impl Fn(&str) -> Result<(), PatchError>,
) -> Result<PatchPlan, PatchError> {
    let mut provider = MemoryAssetProvider::new(blueprint.package_roots.clone());
    snapshots(blueprint, &mut provider)?;
    let entry = blueprint.dependencies[0].uri.clone();
    let authored = load(&mut provider, &entry)?;
    if !same_projections(blueprint, &authored) || blueprint.declarations != authored.declarations {
        return Err(PatchError::UnauthoredBlueprint);
    }

    let mut planner = Planner {
        blueprint,
        scope,
        nodes: HashMap::new(),
        declarations: BTreeMap::new(),
    };
    for op in ops {
        planner.register(op)?;
    }

    let mut expected = Vec::with_capacity(blueprint.dependencies.len());
    expected.resize_with(blueprint.dependencies.len(), Vec::new);
    let mut files = Edits::default();
    for node in blueprint.declarations.iter().cloned() {
        if let Some(node) = files.rewrite(blueprint, node, &mut planner.nodes)? {
            expected[node.span.file_id as usize].push(node);
        }
    }
    if let Some(span) = planner
        .nodes
        .keys()
        .min_by_key(|span| (span.file_id, span.start, span.len))
    {
        return Err(PatchError::Conflict(*span));
    }
    for (file_id, mut nodes) in planner.declarations {
        files
            .file(blueprint, file_id)?
            .append_declarations(&mut nodes)?;
        expected[file_id as usize].extend(nodes);
    }

    let sources = files.apply(&mut provider)?;
    let candidate = if sources.is_empty() {
        authored
    } else {
        load(&mut provider, &entry)?
    };
    check_meaning(blueprint, &expected, &candidate)?;
    // This validates expression syntax and declarations without assuming the caller's tag registry.
    candidate.extract_manifest()?;
    Ok(PatchPlan {
        baseline,
        sources,
        draft: BlueprintDraft::new(candidate),
    })
}

fn snapshots(
    blueprint: &UiBlueprint,
    provider: &mut MemoryAssetProvider,
) -> Result<(), PatchError> {
    if blueprint.dependencies.is_empty()
        || blueprint.dependencies.len() != blueprint.source_snapshots.len()
    {
        return Err(PatchError::MissingSnapshots);
    }
    let mut snapshots = BTreeMap::new();
    for (index, dependency) in blueprint.dependencies.iter().enumerate() {
        let snapshot = blueprint
            .source_snapshot(dependency.file_id)
            .filter(|snapshot| {
                dependency.file_id as usize == index
                    && snapshot.uri() == Some(&dependency.uri)
                    && snapshot.revision() == Some(dependency.rev)
            })
            .ok_or(PatchError::InvalidSnapshot(dependency.file_id))?;
        let uri = dependency.uri.as_str();
        match snapshots.entry(uri) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(snapshot);
                provider
                    .insert(uri, AssetBytes::Shared(Arc::from(snapshot.bytes())))
                    .map_err(|_| PatchError::InvalidOverlay(uri.to_owned()))?;
            }
            std::collections::btree_map::Entry::Occupied(entry) if *entry.get() != snapshot => {
                return Err(PatchError::InvalidSnapshot(dependency.file_id));
            }
            _ => {}
        }
    }
    Ok(())
}

fn load(provider: &mut MemoryAssetProvider, entry: &AssetUri) -> Result<UiBlueprint, PatchError> {
    match load_blueprint(provider, entry)? {
        LoadOutcome::Ready(blueprint) => Ok(blueprint),
        LoadOutcome::Pending { .. } => Err(PatchError::InvalidOverlay(entry.as_str().to_owned())),
    }
}

fn same_projections(a: &UiBlueprint, b: &UiBlueprint) -> bool {
    fn projections(blueprint: &UiBlueprint) -> impl Iterator<Item = (u32, &AssetUri, &str)> {
        blueprint
            .dependencies
            .iter()
            .map(|dep| (dep.file_id, &dep.uri, dep.namespace.as_str()))
    }
    a.package_roots == b.package_roots && projections(a).eq(projections(b))
}

fn check_meaning(
    baseline: &UiBlueprint,
    expected: &[Vec<BlueprintNode>],
    candidate: &UiBlueprint,
) -> Result<(), PatchError> {
    // Imports are unchanged, so the loader still owns cross-file ordering. Compare each file's
    // declarations in order, including the projected children of any theme imports.
    if !same_projections(baseline, candidate) {
        return Err(PatchError::MeaningChanged("import graph".to_owned()));
    }
    let mut actual = vec![Vec::new(); expected.len()];
    for node in &candidate.declarations {
        actual[node.span.file_id as usize].push(node);
    }
    for (file_id, (expected, actual)) in expected.iter().zip(actual).enumerate() {
        if expected.len() != actual.len()
            || !expected.iter().zip(actual).all(|(a, b)| same_node(a, b))
        {
            let dep = &baseline.dependencies[file_id];
            let scope = format!(
                "{} (file ID {}, namespace `{}`)",
                dep.uri, file_id, dep.namespace
            );
            return Err(PatchError::MeaningChanged(scope));
        }
    }
    Ok(())
}

fn same_node(a: &BlueprintNode, b: &BlueprintNode) -> bool {
    a.tag == b.tag
        && a.span.file_id == b.span.file_id
        && a.exported == b.exported
        && a.has_block == b.has_block
        && a.entries.len() == b.entries.len()
        && a.entries
            .iter()
            .zip(b.entries.iter())
            .all(|(a, b)| same_entry(a, b))
        && a.children.len() == b.children.len()
        && a.children
            .iter()
            .zip(&b.children)
            .all(|(a, b)| same_node(a, b))
}

fn same_entry(a: &BlueprintEntry, b: &BlueprintEntry) -> bool {
    a.span.file_id == b.span.file_id
        && a.name == b.name
        && a.value == b.value
        && a.annotation == b.annotation
}

struct Planner<'a, F> {
    blueprint: &'a UiBlueprint,
    scope: F,
    nodes: Changes,
    declarations: BTreeMap<u32, Vec<BlueprintNode>>,
}

impl<'a, F: Fn(&str) -> Result<(), PatchError>> Planner<'a, F> {
    fn require_write(&self, file_id: u32) -> Result<(), PatchError> {
        let uri = self
            .blueprint
            .source_snapshot(file_id)
            .and_then(SourceSnapshot::uri)
            .ok_or(PatchError::InvalidSnapshot(file_id))?
            .as_str();
        (self.scope)(uri)
    }

    fn target(&self, address: &NodeAddress) -> Result<&'a BlueprintNode, PatchError> {
        let templates = self.blueprint.declarations("template");
        let context = || format!("{address:?}");
        let node = match address {
            NodeAddress::Template(name) => unique(
                templates.filter(|node| {
                    declaration_name(self.blueprint, node).as_deref() == Some(name.as_str())
                }),
                context,
            )?,
            NodeAddress::Key(key) => {
                let mut matches = Vec::new();
                for template in templates {
                    collect_nodes(&template.children, &mut matches, &|node| {
                        node_key(node) == Some(key.as_str())
                    });
                }
                unique(matches.into_iter(), context)?
            }
            NodeAddress::SourceSpan(span) => {
                let mut matches = Vec::new();
                for template in templates {
                    collect_nodes(&template.children, &mut matches, &|node| node.span == *span);
                }
                unique(matches.into_iter(), context)?
            }
        };
        let node = node.ok_or_else(|| PatchError::UnknownTarget(context()))?;
        self.require_write(node.span.file_id)?;
        Ok(node)
    }

    fn exclusive(&mut self, span: SourceSpan, change: Change) -> Result<(), PatchError> {
        match self.nodes.entry(span) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(change);
                Ok(())
            }
            std::collections::hash_map::Entry::Occupied(_) => Err(PatchError::Conflict(span)),
        }
    }

    fn amend(
        &mut self,
        span: SourceSpan,
    ) -> Result<(&mut Vec<BlueprintEntry>, &mut Vec<BlueprintNode>), PatchError> {
        match self.nodes.entry(span).or_insert_with(|| Change::Amend {
            props: Vec::new(),
            children: Vec::new(),
        }) {
            Change::Amend { props, children } => Ok((props, children)),
            _ => Err(PatchError::Conflict(span)),
        }
    }

    fn register(&mut self, op: &PatchOp) -> Result<(), PatchError> {
        match op {
            PatchOp::RemoveNode { target } => {
                self.exclusive(self.target(target)?.span, Change::Replace(None))
            }
            PatchOp::UpdateProps { target, props } => {
                let target = self.target(target)?;
                let (changes, _) = self.amend(target.span)?;
                for prop in props {
                    let key = property_key(target, prop);
                    if changes.iter().any(|old| property_key(target, old) == key) {
                        return Err(PatchError::Conflict(target.span));
                    }
                    unique(
                        target
                            .entries
                            .iter()
                            .filter(|entry| property_key(target, entry) == key),
                        || format!("property {key:?} on {:?}", target.span),
                    )?;
                    changes.push(prop.clone());
                }
                Ok(())
            }
            PatchOp::UpsertNode { parent, node } => {
                let parent = self.target(parent)?;
                let key = node_key(node);
                let existing = unique(
                    parent.children.iter().filter(|child| match key {
                        Some(key) => node_key(child) == Some(key),
                        None => node.span.len != 0 && child.span == node.span,
                    }),
                    || format!("child {key:?} of {:?}", parent.span),
                )?;
                if let Some(existing) = existing {
                    self.require_write(existing.span.file_id)?;
                    return self.exclusive(existing.span, Change::Replace(Some(node.clone())));
                }
                if parent.tag == "slot" && !parent.has_block {
                    return Err(PatchError::Unsupported(
                        "adding a child to a blockless slot would change its projection role"
                            .to_owned(),
                    ));
                }
                let (_, children) = self.amend(parent.span)?;
                if key.is_some() && children.iter().any(|child| node_key(child) == key) {
                    return Err(PatchError::Conflict(parent.span));
                }
                children.push(node.clone());
                Ok(())
            }
            PatchOp::UpsertStyle { style } => self.style(style),
            PatchOp::SetLocalState { path, value } => {
                self.definition(path, "state", PropExpr::Literal(value.clone()))
            }
            PatchOp::SetComputed { path, expression } => {
                self.definition(path, "computed", PropExpr::Expression(expression.clone()))
            }
            _ => Err(PatchError::Unsupported(
                "unknown PatchOp variant".to_owned(),
            )),
        }
    }

    fn style(&mut self, style: &BlueprintNode) -> Result<(), PatchError> {
        let selector = style
            .arg(0)
            .and_then(BlueprintEntry::as_str)
            .filter(|_| style.tag == "style")
            .ok_or_else(|| {
                PatchError::Unsupported("expected a style declaration and selector".to_owned())
            })?;
        let file_id = style.span.file_id;
        self.require_write(file_id)?;
        let existing = unique(
            self.blueprint.declarations("style").filter(|old| {
                old.span.file_id == file_id
                    && old.arg(0).and_then(BlueprintEntry::as_str) == Some(selector)
            }),
            || format!("style `{selector}` in file ID {file_id}"),
        )?;
        if let Some(old) = existing {
            self.exclusive(old.span, Change::Replace(Some(style.clone())))
        } else {
            self.declare(style.clone())
        }
    }

    fn definition(
        &mut self,
        path: &str,
        tag: &'static str,
        value: PropExpr,
    ) -> Result<(), PatchError> {
        if !valid_name(path) || path == "ui.input.device" {
            return Err(PatchError::Unsupported(format!(
                "invalid authored local path `{path}`"
            )));
        }
        let is_definition =
            |node: &&BlueprintNode| matches!(node.tag.as_str(), "state" | "computed");
        let existing = unique(
            self.blueprint
                .declarations
                .iter()
                .filter(is_definition)
                .filter(|node| declaration_name(self.blueprint, node).as_deref() == Some(path)),
            || format!("local declaration `{path}`"),
        )?;
        if let Some(old) = existing {
            if tag == "state" && old.tag != "state" {
                return Err(PatchError::Unsupported(format!(
                    "`{path}` is computed and has no authored state initializer"
                )));
            }
            self.require_write(old.span.file_id)?;
            return self.exclusive(old.span, Change::Definition { tag, value });
        }
        if self
            .blueprint
            .declarations("extern")
            .any(|node| node.arg(0).and_then(BlueprintEntry::as_str) == Some(path))
        {
            return Err(PatchError::Unsupported(format!(
                "`{path}` is a host extern"
            )));
        }
        if tag == "state" {
            return Err(PatchError::UnknownTarget(format!(
                "authored state `{path}`"
            )));
        }
        let (file_id, name) = if let Some((namespace, name)) = path.rsplit_once("::") {
            let dependency = unique(
                self.blueprint
                    .dependencies
                    .iter()
                    .filter(|dependency| dependency.namespace == namespace),
                || format!("source namespace `{namespace}`"),
            )?
            .ok_or_else(|| PatchError::UnknownTarget(format!("source namespace `{namespace}`")))?;
            (dependency.file_id, name)
        } else {
            (0, path)
        };
        self.require_write(file_id)?;
        let span = SourceSpan {
            file_id,
            ..SourceSpan::default()
        };
        let argument = |value| BlueprintEntry {
            name: None,
            value,
            annotation: None,
            span,
        };
        self.declare(BlueprintNode {
            tag: tag.into(),
            entries: Arc::from([
                argument(PropExpr::Literal(UiValue::Str(name.into()))),
                argument(value),
            ]),
            children: Vec::new(),
            span,
            exported: false,
            has_block: false,
        })
    }

    fn declare(&mut self, node: BlueprintNode) -> Result<(), PatchError> {
        let declarations = self.declarations.entry(node.span.file_id).or_default();
        if declarations.iter().any(|old| {
            (old.tag == node.tag || old.tag != "style" && node.tag != "style")
                && old.arg(0).and_then(BlueprintEntry::as_str)
                    == node.arg(0).and_then(BlueprintEntry::as_str)
        }) {
            return Err(PatchError::Conflict(node.span));
        }
        declarations.push(node);
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    name.split("::")
        .flat_map(|part| part.split('.'))
        .all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
        })
}

fn declaration_name<'a>(
    blueprint: &UiBlueprint,
    node: &'a BlueprintNode,
) -> Option<std::borrow::Cow<'a, str>> {
    Some(blueprint.canonical_name(node.span.file_id, node.arg(0)?.as_str()?))
}

fn node_key(node: &BlueprintNode) -> Option<&str> {
    let value = |field| node.prop(field).and_then(BlueprintEntry::as_str);
    (node.tag != "render-slot")
        .then(|| value("id"))
        .flatten()
        .or_else(|| (node.tag != "for").then(|| value("key")).flatten())
}

fn collect_nodes<'a>(
    nodes: &'a [BlueprintNode],
    matches: &mut Vec<&'a BlueprintNode>,
    predicate: &impl Fn(&BlueprintNode) -> bool,
) {
    for node in nodes {
        if predicate(node) {
            matches.push(node);
        }
        collect_nodes(&node.children, matches, predicate);
    }
}

fn unique<T>(
    mut matches: impl Iterator<Item = T>,
    describe: impl FnOnce() -> String,
) -> Result<Option<T>, PatchError> {
    let first = matches.next();
    if matches.next().is_some() {
        return Err(PatchError::AmbiguousTarget(describe()));
    }
    Ok(first)
}

fn property_key<'a>(node: &BlueprintNode, entry: &'a BlueprintEntry) -> Option<&'a str> {
    if matches!(
        node.tag.as_str(),
        "if" | "else-if" | "else" | "for" | "slot" | "use"
    ) {
        entry.name.as_deref()
    } else {
        Some(canonical_property(
            &node.tag,
            entry.name.as_deref().unwrap_or("value"),
        ))
    }
}

#[derive(Default)]
struct Edits<'a>(BTreeMap<u32, (&'a str, FileEdits<'a>)>);

impl<'a> Edits<'a> {
    fn file(
        &mut self,
        blueprint: &'a UiBlueprint,
        file_id: u32,
    ) -> Result<&mut FileEdits<'a>, PatchError> {
        let snapshot = blueprint
            .source_snapshot(file_id)
            .ok_or(PatchError::InvalidSnapshot(file_id))?;
        let uri = snapshot
            .uri()
            .ok_or(PatchError::InvalidSnapshot(file_id))?
            .as_str();
        let text = std::str::from_utf8(snapshot.bytes())
            .map_err(|_| PatchError::InvalidSnapshot(file_id))?;
        Ok(&mut self
            .0
            .entry(file_id)
            .or_insert_with(|| (uri, FileEdits::new(text)))
            .1)
    }

    fn rewrite(
        &mut self,
        blueprint: &'a UiBlueprint,
        mut node: BlueprintNode,
        changes: &mut Changes,
    ) -> Result<Option<BlueprintNode>, PatchError> {
        let file_id = node.span.file_id;
        let amend = match changes.remove(&node.span) {
            Some(Change::Replace(mut replacement)) => {
                let file = self.file(blueprint, file_id)?;
                if let Some(replacement) = &mut replacement {
                    file.replace_node(&node, replacement)?;
                } else {
                    file.remove_node(&node)?;
                }
                return Ok(replacement);
            }
            Some(Change::Definition { tag, value }) => {
                self.file(blueprint, file_id)?
                    .definition(&mut node, tag, value)?;
                return Ok(Some(node));
            }
            Some(Change::Amend { props, children }) => Some((props, children)),
            None => None,
        };
        // A shorthand event has a synthetic child at the same span. Only the authored node can
        // own a mutation at that span, and a span address matching both is rejected up front.
        let appended = match amend {
            Some((props, children)) => self
                .file(blueprint, file_id)?
                .amend(&mut node, props, children)?,
            None => Vec::new(),
        };
        let mut rewritten = Vec::with_capacity(node.children.len() + appended.len());
        for child in node.children {
            if let Some(child) = self.rewrite(blueprint, child, changes)? {
                rewritten.push(child);
            }
        }
        rewritten.extend(appended);
        node.children = rewritten;
        Ok(Some(node))
    }

    fn apply(
        self,
        provider: &mut MemoryAssetProvider,
    ) -> Result<BTreeMap<String, Source>, PatchError> {
        let mut physical = BTreeMap::<_, FileEdits<'_>>::new();
        for (_, (uri, file)) in self.0 {
            match physical.entry(uri) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(file);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().merge(file)
                }
            }
        }
        let mut sources = BTreeMap::new();
        for (uri, file) in physical {
            if let Some(source) = file.apply(uri)? {
                provider
                    .insert(uri, AssetBytes::Shared(Arc::from(source.text().as_bytes())))
                    .map_err(|_| PatchError::InvalidOverlay(uri.to_owned()))?;
                sources.insert(uri.to_owned(), source);
            }
        }
        Ok(sources)
    }
}
