//! Bounded, transactional edits to declarative UI sources.

use crate::{
    BlueprintEntry, BlueprintError, BlueprintNode as Node, DataStore, MountId, PathOrigin,
    PathPrivacy, PropExpr, SourceSpan as Span, UiBlueprint, UiValue,
    asset::{AssetUri, binding_uri, valid_scheme},
    blueprint::{invalid, namespace_segment},
    macros::{accessors, data_records},
    patch::{
        CompiledModule, MountOptions, MountedBlueprint, canonical_property, is_flow, is_text_tag,
        mount_internal, patch_draft,
    },
    value::{is_asset_path, is_system_token, token_path},
};
use fret_core::UiTree;
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::SmolStr;
use std::{fmt, ops::BitOr, sync::Arc};

data_records! {
    [Clone, Copy, PartialEq, Eq] pub enum SandboxLimit {
        Nodes, Depth, ForItems, Bindings, Computed, ExprOps, StringBytes, PatchOpsPerBatch, EventOps,
    }
    /// Bounds source nodes and entries, expanded visits, expression work, and individual strings.
    [Clone, Copy, PartialEq, Eq] pub struct SandboxLimits {
        pub max_nodes: usize, pub max_depth: usize, pub max_for_items: usize, pub max_bindings: usize,
        pub max_computed: usize, pub max_expr_ops: usize, pub max_string_bytes: usize, pub max_patch_ops_per_batch: usize,
        pub max_event_ops: usize,
    }
    #[non_exhaustive]
    [Clone, Copy, PartialEq, Eq] pub enum ValidationKind {
        Limit(SandboxLimit), Namespace, Tag, ReadPath, WritePath, Action, Asset, Address, StaleDraft, Unmounted, MissingNode, Blueprint,
    }
    [Clone, PartialEq, Eq] pub struct ValidationIssue {
        pub kind: ValidationKind, pub span: Span, pub message: String,
    }
    /// An action the host can dispatch after obtaining any required confirmation.
    [Clone, Default] pub struct ActionPermission { pub confirmation: Option<SmolStr>, }
    /// Capabilities apply to a single mount.
    [Clone, Default] pub struct SandboxPolicy {
        pub limits: SandboxLimits, pub allowed_tags: SandboxTags, allowed_namespaces: FxHashSet<MountId>,
        readable_host_paths: FxHashSet<SmolStr>, writable_host_paths: FxHashSet<SmolStr>,
        allowed_actions: FxHashMap<SmolStr, ActionPermission>,
        /// Canonical local and package-qualified assets granted to this mount.
        allowed_assets: FxHashSet<SmolStr>, allowed_schemes: FxHashSet<SmolStr>, trusted: bool,
    }
    [Clone, PartialEq, Eq] pub enum NodeAddress { Template(SmolStr), Key(SmolStr), SourceSpan(Span), }
    #[non_exhaustive]
    [Clone, PartialEq] pub enum PatchOp {
        UpsertNode { parent: NodeAddress, node: Node },
        UpdateProps { target: NodeAddress, props: Vec<BlueprintEntry> },
        RemoveNode { target: NodeAddress },
        UpsertStyle { style: Node },
        SetLocalState { path: SmolStr, value: UiValue },
        SetComputed { path: SmolStr, expression: SmolStr },
    }
    /// An editable source snapshot. A successful batch advances it to the new mounted source.
    [Clone] pub struct BlueprintDraft { source: Arc<UiBlueprint>, }
    [Clone] pub(crate) struct Sandbox { pub policy: Arc<SandboxPolicy>, pub namespace: MountId, }
}
pub(crate) type Checked<T> = Result<T, ValidationIssue>;

impl fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} at byte {}: {}",
            self.kind, self.span.start, self.message
        )
    }
}
impl std::error::Error for ValidationIssue {}

accessors! {
    fn issue(kind: ValidationKind, span: Span, message: impl Into<String>) -> ValidationIssue =
        ValidationIssue { kind, span, message: message.into() };
}
impl SandboxLimit {
    accessors! {
        pub(crate) fn issue(self, max: usize, span: Span) -> ValidationIssue =
            issue(ValidationKind::Limit(self), span, format!("{self:?} limit of {max} exceeded"));
    }
}
impl From<BlueprintError> for ValidationIssue {
    accessors! { fn from(error: BlueprintError) -> Self = issue(ValidationKind::Blueprint, error.span, error.message); }
}
impl From<ValidationIssue> for BlueprintError {
    accessors! { fn from(issue: ValidationIssue) -> Self = invalid(issue.span, issue.message); }
}
impl Default for SandboxLimits {
    accessors! {
        fn default() -> Self = Self {
            max_nodes: 4096, max_depth: 64, max_for_items: 512, max_bindings: 4096,
            max_computed: 128, max_expr_ops: 128, max_string_bytes: 16 * 1024, max_patch_ops_per_batch: 128, max_event_ops: 32,
        };
    }
}
impl SandboxLimits {
    accessors! {
        pub(crate) fn check(self, kind: SandboxLimit, count: usize, span: Span) -> Checked<()> = {
            let limit = match kind {
                SandboxLimit::Nodes => self.max_nodes, SandboxLimit::Depth => self.max_depth,
                SandboxLimit::ForItems => self.max_for_items, SandboxLimit::Bindings => self.max_bindings,
                SandboxLimit::Computed => self.max_computed, SandboxLimit::ExprOps => self.max_expr_ops,
                SandboxLimit::StringBytes => self.max_string_bytes, SandboxLimit::PatchOpsPerBatch => self.max_patch_ops_per_batch,
                SandboxLimit::EventOps => self.max_event_ops,
            };
            (count <= limit).then_some(()).ok_or_else(|| kind.issue(limit, span))
        };
    }
}

/// Sealed primitive categories. Unknown tags have no capability bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxTags(u8);
impl SandboxTags {
    pub const NONE: Self = Self(0);
    pub const BOX: Self = Self(1);
    pub const TEXT: Self = Self(2);
    pub const SPRITE: Self = Self(4);
    pub const VIEWPORT: Self = Self(8);
    pub const CUSTOM: Self = Self(16);

    accessors! {
        fn contains(self, tag: Self) -> bool = self.0 & tag.0 != 0;
        fn allows(self, tag: &str) -> bool = self.contains(match tag {
            "box" | "scroll_view" | "scroll-view" | "scroll_bar" | "toggle" | "drag_number" | "dropdown"
                | "tree_view" | "tabs" | "slider" => Self::BOX,
            tag if is_text_tag(tag) => Self::TEXT,
            "sprite" | "nine_slice" | "icon" => Self::SPRITE,
            "viewport" => Self::VIEWPORT,
            "custom" => Self::CUSTOM,
            _ => return false,
        });
    }
}
impl Default for SandboxTags {
    accessors! { fn default() -> Self = Self::BOX | Self::TEXT | Self::SPRITE; }
}
impl BitOr for SandboxTags {
    type Output = Self;
    accessors! { fn bitor(self, rhs: Self) -> Self = Self(self.0 | rhs.0); }
}
impl SandboxPolicy {
    accessors! {
        /// Grants the given namespace. Host paths, actions, and assets require their own grants.
        pub fn for_mount(namespace: MountId) -> Self = Self {
            allowed_namespaces: FxHashSet::from_iter([namespace]), ..Self::default()
        };
        /// Gives host-owned editors the ordinary authoring privileges of a trusted mount.
        /// Existing sandboxed mounts continue to use their original policy.
        pub fn trusted() -> Self = Self { trusted: true, ..Self::default() };
    }

    pub fn allow_namespace(&mut self, namespace: MountId) -> &mut Self {
        self.allowed_namespaces.insert(namespace);
        self
    }

    pub fn allow_read(&mut self, path: impl Into<SmolStr>) -> &mut Self {
        self.readable_host_paths.insert(path.into());
        self
    }

    pub fn allow_write(&mut self, path: impl Into<SmolStr>) -> &mut Self {
        self.writable_host_paths.insert(path.into());
        self
    }

    pub fn allow_action(
        &mut self,
        name: impl Into<SmolStr>,
        permission: ActionPermission,
    ) -> &mut Self {
        self.allowed_actions.insert(name.into(), permission);
        self
    }

    /// Grants an exact canonical local or package-qualified asset URI.
    pub fn allow_asset(&mut self, uri: impl Into<SmolStr>) -> &mut Self {
        let uri = uri.into();
        if AssetUri::new(&uri).is_ok_and(|canonical| {
            canonical.scheme().is_none() && canonical.as_str() == uri.as_str()
        }) {
            self.allowed_assets.insert(uri);
        }
        self
    }

    /// Grants canonical asset URIs under a bare lowercase scheme such as `asset`.
    pub fn allow_scheme(&mut self, scheme: impl Into<SmolStr>) -> &mut Self {
        let scheme = scheme.into();
        if valid_scheme(&scheme) {
            self.allowed_schemes.insert(scheme);
        }
        self
    }

    pub(crate) fn check_asset(&self, uri: &str, span: Span) -> Checked<()> {
        if self.trusted {
            return Ok(());
        }
        self.limits
            .check(SandboxLimit::StringBytes, uri.len(), span)?;
        if let Ok(canonical) = AssetUri::new(uri)
            && canonical.as_str() == uri
            && let Some(scheme) = canonical.scheme()
        {
            return self
                .allowed_schemes
                .contains(scheme)
                .then_some(())
                .ok_or_else(|| {
                    issue(
                        ValidationKind::Asset,
                        span,
                        format!("asset scheme `{scheme}` is not allowed for `{uri}`"),
                    )
                });
        }
        self.allowed_assets
            .contains(uri)
            .then_some(())
            .ok_or_else(|| {
                issue(
                    ValidationKind::Asset,
                    span,
                    format!("asset `{uri}` is not allowed"),
                )
            })
    }
}

impl MountedBlueprint {
    /// Returns the policy that must authorize source reads when reloading a sandboxed mount.
    pub fn sandbox_policy(&self) -> Option<&SandboxPolicy> {
        Some(&self.sandbox()?.policy)
    }
}

impl Sandbox {
    fn tightened(&self, policy: &SandboxPolicy) -> Checked<Self> {
        if policy.trusted {
            return Ok(self.clone());
        }
        let mut next = self.policy.as_ref().clone();
        next.allowed_namespaces
            .retain(|namespace| policy.allowed_namespaces.contains(namespace));
        next.allowed_tags = SandboxTags(next.allowed_tags.0 & policy.allowed_tags.0);
        next.readable_host_paths
            .retain(|path| policy.readable_host_paths.contains(path));
        next.writable_host_paths
            .retain(|path| policy.writable_host_paths.contains(path));
        next.allowed_assets
            .retain(|path| policy.allowed_assets.contains(path));
        next.allowed_schemes
            .retain(|scheme| policy.allowed_schemes.contains(scheme));
        next.allowed_actions.retain(|action, current| {
            let Some(grant) = policy.allowed_actions.get(action) else {
                return false;
            };
            if let Some(confirmation) = &grant.confirmation {
                current.confirmation = Some(confirmation.clone());
            }
            true
        });
        let previous = &mut next.limits;
        let current = policy.limits;
        previous.max_nodes = previous.max_nodes.min(current.max_nodes);
        previous.max_depth = previous.max_depth.min(current.max_depth);
        previous.max_for_items = previous.max_for_items.min(current.max_for_items);
        previous.max_bindings = previous.max_bindings.min(current.max_bindings);
        previous.max_computed = previous.max_computed.min(current.max_computed);
        previous.max_expr_ops = previous.max_expr_ops.min(current.max_expr_ops);
        previous.max_event_ops = previous.max_event_ops.min(current.max_event_ops);
        previous.max_string_bytes = previous.max_string_bytes.min(current.max_string_bytes);
        previous.max_patch_ops_per_batch = previous
            .max_patch_ops_per_batch
            .min(current.max_patch_ops_per_batch);
        Self::new(&next, Some(&self.namespace))?.ok_or_else(|| {
            issue(
                ValidationKind::Namespace,
                Span::default(),
                "expected an untrusted policy",
            )
        })
    }

    accessors! {
        fn new(policy: &SandboxPolicy, namespace: Option<&MountId>) -> Checked<Option<Self>> = {
            if policy.trusted { return Ok(None); }
            let namespace = namespace.filter(|id| {
                id.0.split_once('.').is_some_and(|(kind, name)| {
                    matches!(kind, "mod" | "ai") && namespace_segment(name)
                }) && policy.allowed_namespaces.contains(id)
            }).ok_or_else(|| issue(ValidationKind::Namespace, Span::default(), "mount namespace is not allowed"))?;
            Ok(Some(Self { policy: Arc::new(policy.clone()), namespace: namespace.clone() }))
        };
        pub(crate) fn access(&self, store: &DataStore, name: &str, origin: PathOrigin,
            write: bool, span: Span) -> Checked<()> = {
            use PathOrigin::*;
            let visible = store.find_path(name).is_none_or(|id| {
                store.origin(id) == Some(origin) && store.privacy(id) != Some(PathPrivacy::Secret)
            });
            let allowed = match origin {
                Host => !name.starts_with("mod.") && !name.starts_with("ai.")
                    && self.policy.readable_host_paths.contains(name)
                    && (!write || self.policy.writable_host_paths.contains(name)),
                Local => self.namespace.contains(name),
                Token => !write && (self.namespace.contains(name) || is_system_token(name)),
                Asset => !write && binding_uri(name).is_some_and(|uri| self.policy.check_asset(uri, span).is_ok()),
            };
            let kind = if write { ValidationKind::WritePath } else { ValidationKind::ReadPath };
            (visible && allowed).then_some(()).ok_or_else(|| issue(kind, span, format!("path `{name}` is not accessible")))
        };
        pub(crate) fn action(&self, name: &str, span: Span) -> Checked<SmolStr> = {
            let name = if namespace_segment(name) { self.namespace.qualify(name) } else { name.into() };
            let allowed = self.namespace.contains(&name) && name.split('.').all(namespace_segment)
                && self.policy.allowed_actions.contains_key(&name);
            allowed.then_some(name).ok_or_else(|| issue(ValidationKind::Action, span, "action is not allowed"))
        };
        pub(crate) fn confirmation(&self, name: &str) -> Option<&str> =
            self.policy.allowed_actions.get(name)?.confirmation.as_deref();
        pub(crate) fn validate_source(&self, source: &UiBlueprint) -> Checked<()> = {
            let policy = &self.policy;
            let computed = source.declarations("computed").count();
            policy.limits.check(SandboxLimit::Computed, computed, Span::default())?;
            Scan { limits: policy.limits, tags: policy.allowed_tags, nodes: 0, bindings: 0 }
                .nodes(&source.declarations, 1, false)
        };
        pub(crate) fn validate_module(&self, module: &CompiledModule, store: &DataStore, template: &str) -> Checked<()> = {
            let source = module.documents();
            for node in source.declarations("extern") {
                self.access(store, node.name()?, PathOrigin::Host, false, node.span)?;
            }
            let locals = source.declarations.iter().filter(|node| is_definition(node))
                .map(|node| source.qualified(node).map(std::borrow::Cow::into_owned)).collect::<Result<FxHashSet<_>, _>>()?;
            let manifest = module.manifest(template)?;
            for (paths, write) in [(&manifest.read_paths, false), (&manifest.write_paths, true)] {
                for entry in paths {
                    if entry.instance_local { continue; } // The mount range is checked after instance resolution.
                    use PathOrigin::*;
                    let name = entry.name.as_str();
                    let origin = if is_asset_path(name) { Asset } else if token_path(name) { Token } else if locals.contains(name) { Local } else { Host };
                    let scoped = (matches!(origin, Local | Token) && !is_system_token(name)).then(|| self.namespace.qualify(name));
                    self.access(store, scoped.as_deref().unwrap_or(name), origin, write, entry.span)?;
                }
            }
            for entry in manifest.actions { self.action(&entry.name, entry.span)?; }
            for entry in manifest.assets {
                self.policy.check_asset(&entry.name, entry.span)?;
            }
            Ok(())
        };
    }
}
data_records! {
    [] struct Scan { limits: SandboxLimits, tags: SandboxTags, nodes: usize, bindings: usize }
}
impl Scan {
    fn nodes(&mut self, nodes: &[Node], depth: usize, elements: bool) -> Checked<()> {
        for node in nodes {
            let span = node.span;
            self.visit(1 + node.entries.len(), depth, span)?;
            self.string(&node.tag, span)?;
            let metadata = matches!(node.tag.as_str(), "on" | "tokens" | "state" | "param");
            let element = elements && !is_flow(&node.tag) && !metadata;
            let material = if element {
                node.entries
                    .iter()
                    .any(|entry| canonical_property(&node.tag, entry.field()) == "material")
            } else {
                node.tag == "style"
                    && node
                        .children
                        .iter()
                        .any(|property| canonical_property("", &property.tag) == "material")
            };
            if element && !self.tags.allows(&node.tag)
                || material && !self.tags.contains(SandboxTags::CUSTOM)
            {
                return Err(issue(
                    ValidationKind::Tag,
                    span,
                    "tag or material capability is not allowed",
                ));
            }
            for entry in node.entries.iter() {
                self.entry(entry, depth)?;
            }
            self.nodes(
                &node.children,
                depth + 1,
                !metadata && (elements || node.tag == "template"),
            )?;
        }
        Ok(())
    }
    accessors! {
        fn visit(&mut self, count: usize, depth: usize, span: Span) -> Checked<()> = {
            self.nodes = self.nodes.saturating_add(count);
            self.limits.check(SandboxLimit::Nodes, self.nodes, span)?;
            self.limits.check(SandboxLimit::Depth, depth, span)
        };
        fn string(&self, text: &str, span: Span) -> Checked<()> =
            self.limits.check(SandboxLimit::StringBytes, text.len(), span);
        fn entry(&mut self, entry: &BlueprintEntry, depth: usize) -> Checked<()> = {
            let span = entry.span;
            for text in [&entry.name, &entry.annotation].into_iter().flatten() {
                self.string(text, span)?;
            }
            let text = match &entry.value {
                PropExpr::Literal(value) => return self.value(value, depth, span),
                PropExpr::Asset(uri) => uri.as_str(),
                PropExpr::Binding(text) | PropExpr::Expression(text) | PropExpr::Localize(text) | PropExpr::Token(text) => {
                    self.bindings += 1;
                    self.limits.check(SandboxLimit::Bindings, self.bindings, span)?;
                    text.as_str()
                }
            };
            self.string(text, span)
        };
        fn value(&mut self, value: &UiValue, depth: usize, span: Span) -> Checked<()> = match value {
            UiValue::Texture(_) => Err(issue(ValidationKind::Asset, span, "texture literals require a host binding")),
            UiValue::Str(text) => self.string(text, span),
            UiValue::List(values) => self.values(values.iter(), depth + 1, span),
            UiValue::Object(fields) => {
                self.limits.check(SandboxLimit::Nodes, fields.len(), span)?;
                for key in fields.keys() { self.string(key, span)?; }
                self.values(fields.values(), depth + 1, span)
            }
            _ => Ok(()),
        };
        fn values<'a>(&mut self, mut values: impl Iterator<Item = &'a UiValue>, depth: usize, span: Span) -> Checked<()> =
            values.try_for_each(|value| { self.visit(1, depth, span)?; self.value(value, depth, span) });
    }
}

impl BlueprintDraft {
    accessors! {
        pub fn new(source: UiBlueprint) -> Self = Self { source: Arc::new(source) };
        pub fn from_mounted(mounted: &MountedBlueprint) -> Self = Self { source: mounted.source().clone() };
        pub fn source(&self) -> &UiBlueprint = &self.source;
        /// Validates and mounts this draft without tracking deltas.
        pub fn mount(&self, tree: &mut UiTree, store: &mut DataStore, template: &str, namespace: Option<MountId>, policy: &SandboxPolicy) -> Result<MountedBlueprint, Vec<ValidationIssue>> =
            self.mount_with_options(tree, store, template, MountOptions { namespace, ..Default::default() }, policy);
        /// Validates and mounts this draft with the requested namespace and optional delta tracking.
        pub fn mount_with_options(&self, tree: &mut UiTree, store: &mut DataStore, template: &str, options: MountOptions, policy: &SandboxPolicy) -> Result<MountedBlueprint, Vec<ValidationIssue>> =
            Sandbox::new(policy, options.namespace.as_ref()).and_then(|sandbox| {
                mount_internal(tree, store, self.source.clone(), template, options, &[], sandbox)
            }).map_err(|issue| vec![issue]);
        pub fn apply(&mut self, tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
            policy: &SandboxPolicy, ops: impl IntoIterator<Item = PatchOp>) -> Result<(), Vec<ValidationIssue>> = {
            let stage = || -> Checked<()> {
                mounted.ensure_mounted(store)?;
                if !Arc::ptr_eq(&self.source, mounted.source()) {
                    return Err(issue(ValidationKind::StaleDraft, Span::default(), "draft source has changed"));
                }
                let sandbox = match mounted.sandbox() {
                    Some(sandbox) => Some(sandbox.tightened(policy)?),
                    None => Sandbox::new(policy, Some(mounted.namespace()))?,
                };
                let mut ops = ops.into_iter().enumerate().peekable();
                if ops.peek().is_none() { return Ok(()); }
                let mut candidate = self.source.as_ref().clone();
                let mut writes = FxHashSet::default();
                for (index, op) in ops {
                    if let Some(sandbox) = &sandbox {
                        sandbox.policy.limits.check(SandboxLimit::PatchOpsPerBatch, index + 1, Span::default())?;
                    }
                    edit(&mut candidate, op, &mut writes)?;
                }
                let candidate = Arc::new(candidate);
                patch_draft(tree, store, mounted, candidate.clone(), sandbox, &writes)?;
                self.source = candidate;
                Ok(())
            };
            stage().map_err(|issue| vec![issue])
        };
    }
}

fn edit(source: &mut UiBlueprint, op: PatchOp, writes: &mut FxHashSet<SmolStr>) -> Checked<()> {
    match op {
        PatchOp::UpsertNode { parent, node } => {
            let path = find(source, &parent)?;
            let (name, span) = (node.key().map(SmolStr::new), node.span);
            let existing = |old: &Node| {
                name.as_deref()
                    .map_or(span != Span::default() && old.span == span, |keyed| {
                        old.key() == Some(keyed)
                    })
            };
            let siblings = children(&mut source.declarations, &path);
            let index = siblings.iter().position(existing);
            put(siblings, index, node);
        }
        PatchOp::UpdateProps { target, props } => {
            let path = find(source, &target)?;
            let (&index, parents) = path.split_last().expect("node address");
            let node = &mut children(&mut source.declarations, parents)[index];
            let tag = &node.tag;
            let mut names = FxHashSet::default();
            let mut merged: Vec<_> = props
                .iter()
                .rev()
                .filter(|&entry| names.insert(prop_key(tag, entry)))
                .cloned()
                .collect();
            merged.extend(
                node.entries
                    .iter()
                    .rev()
                    .filter(|entry| !names.contains(&prop_key(tag, entry)))
                    .cloned(),
            );
            merged.reverse();
            node.entries = merged.into();
        }
        PatchOp::RemoveNode { target } => {
            let path = find(source, &target)?;
            let (&index, parents) = path.split_last().expect("node address");
            children(&mut source.declarations, parents).remove(index);
        }
        PatchOp::UpsertStyle { mut style } => {
            if style.tag != "style" {
                return Err(invalid(style.span, "expected a style declaration").into());
            }
            let selector = style.name()?;
            let index = source.declarations.iter().rposition(|old| {
                old.tag == "style"
                    && old.name().ok() == Some(selector)
                    && (source.dependencies.is_empty() || old.span.file_id == style.span.file_id)
            });
            if let Some(index) = index {
                style.span.file_id = source.declarations[index].span.file_id;
            }
            put(&mut source.declarations, index, style);
        }
        PatchOp::SetLocalState { path, value } => {
            writes.insert(path.clone());
            definition(source, &path, "state", PropExpr::Literal(value))?;
        }
        PatchOp::SetComputed { path, expression } => {
            writes.remove(&path);
            definition(source, &path, "computed", PropExpr::Expression(expression))?;
        }
    }
    Ok(())
}

accessors! {
    fn is_definition(node: &Node) -> bool = matches!(node.tag.as_str(), "state" | "computed");
    fn prop_key<'a>(tag: &str, entry: &'a BlueprintEntry) -> Option<&'a str> =
        if is_flow(tag) { entry.name.as_deref() } else { Some(canonical_property(tag, entry.field())) };
}

accessors! {
    fn walk(source: &UiBlueprint, nodes: &[Node], target: &NodeAddress,
        path: &mut Vec<usize>, found: &mut Option<Vec<usize>>) -> Checked<()> = {
        for (index, node) in nodes.iter().enumerate() {
            let declaration = path.is_empty();
            path.push(index);
            let matches = match target {
                NodeAddress::Template(name) => {
                    declaration
                        && node.tag == "template"
                        && source.qualified(node)?.as_ref() == name.as_str()
                }
                NodeAddress::Key(name) => !declaration && node.key() == Some(name),
                NodeAddress::SourceSpan(span) => !declaration && *span == node.span,
            };
            if matches && found.replace(path.clone()).is_some() {
                return Err(issue(ValidationKind::Address, node.span, "ambiguous node address"));
            }
            if !declaration || node.tag == "template" {
                walk(source, &node.children, target, path, found)?;
            }
            path.pop();
        }
        Ok(())
    };
    fn find(source: &UiBlueprint, target: &NodeAddress) -> Checked<Vec<usize>> = {
        let mut found = None;
        walk(source, &source.declarations, target, &mut Vec::new(), &mut found)?;
        let span = match target { NodeAddress::SourceSpan(span) => *span, _ => Span::default() };
        found.ok_or_else(|| issue(ValidationKind::Address, span, "unknown node address"))
    };
    fn children<'a>(nodes: &'a mut Vec<Node>, path: &[usize]) -> &'a mut Vec<Node> =
        path.iter().fold(nodes, |nodes, &index| &mut nodes[index].children);
    fn put(nodes: &mut Vec<Node>, index: Option<usize>, node: Node) -> () = {
        if let Some(index) = index { nodes[index] = node; } else { nodes.push(node); }
    };
    fn definition(source: &mut UiBlueprint, path: &str, tag: &str, value: PropExpr) -> Checked<()> = {
        let valid = path.split("::").flat_map(|part| part.split('.')).all(namespace_segment);
        if !valid || token_path(path) {
            return Err(invalid(Span::default(), "expected a local path name").into());
        }
        let existing = source.declarations.iter().position(|node| {
            is_definition(node) && source.qualified(node).is_ok_and(|name| name == path)
        });
        if let Some(index) = existing {
            let node = &mut source.declarations[index];
            let mut args = Arc::make_mut(&mut node.entries).iter_mut().filter(|entry| entry.name.is_none());
            let entry = args.nth(1).ok_or_else(|| invalid(node.span, "missing argument 2"))?;
            entry.value = value;
            entry.annotation = None;
            node.tag = tag.into();
            return Ok(());
        }
        let (file_id, name) = path.rsplit_once("::").and_then(|(namespace, name)| {
            let file = source.dependencies.iter().find(|file| file.namespace == namespace)?;
            Some((file.file_id, name))
        }).unwrap_or((0, path));
        let span = Span { file_id, ..Span::default() };
        let entry = |value| BlueprintEntry { name: None, value, annotation: None, span };
        source.declarations.push(Node {
            tag: tag.into(), entries: Arc::from([entry(PropExpr::Literal(UiValue::Str(name.into()))), entry(value)]),
            children: Vec::new(), span, exported: false, has_block: false,
        });
        Ok(())
    };
}
