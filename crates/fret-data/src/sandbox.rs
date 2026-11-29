//! Bounded, transactional edits to declarative UI sources.

use crate::{
    BlueprintEntry, BlueprintError, BlueprintNode as Node, DataStore, MountId, PathOrigin,
    PathPrivacy, PropExpr, SourceSpan as Span, UiBlueprint, UiValue,
    blueprint::{invalid, namespace_segment},
    macros::data_records,
    patch::{MountedBlueprint, mount_draft, patch_draft},
    value::{is_system_token, token_path},
};
use fret_core::UiTree;
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::SmolStr;
use std::{ops::BitOr, sync::Arc};

data_records! {
    [Clone, Copy, PartialEq, Eq] pub enum SandboxLimit {
        Nodes, Depth, ForItems, Bindings, Computed, ExprOps, StringBytes, PatchOpsPerBatch,
    }
    /// Bounds source and expanded nodes (including flow directives), expression work, and individual strings.
    [Clone, Copy, PartialEq, Eq] pub struct SandboxLimits {
        pub max_nodes: usize, pub max_depth: usize, pub max_for_items: usize, pub max_bindings: usize,
        pub max_computed: usize, pub max_expr_ops: usize, pub max_string_bytes: usize, pub max_patch_ops_per_batch: usize,
    }
    [Clone, Copy, PartialEq, Eq] pub enum ValidationKind {
        Limit(SandboxLimit), Namespace, Tag, ReadPath, WritePath, Action, Address, StaleDraft, Blueprint,
    }
    [Clone, PartialEq, Eq] pub struct ValidationIssue {
        pub kind: ValidationKind, pub span: Span, pub message: String,
    }
    /// An action the host can dispatch after obtaining any required confirmation.
    [Clone, Default] pub struct ActionPermission { pub confirmation: Option<SmolStr>, }
    /// Capabilities apply to a single mount and use exact, fully qualified names.
    [Clone, Default] pub struct SandboxPolicy {
        pub limits: SandboxLimits, pub allowed_tags: SandboxTags, pub allowed_namespaces: FxHashSet<MountId>,
        pub readable_host_paths: FxHashSet<SmolStr>, pub writable_host_paths: FxHashSet<SmolStr>,
        pub allowed_actions: FxHashMap<SmolStr, ActionPermission>, trusted: bool,
    }
    [Clone, PartialEq, Eq] pub enum NodeAddress { Template(SmolStr), Key(SmolStr), SourceSpan(Span), }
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

impl ValidationIssue {
    fn new(kind: ValidationKind, span: Span, message: impl Into<String>) -> Self {
        Self {
            kind,
            span,
            message: message.into(),
        }
    }
}
impl From<BlueprintError> for ValidationIssue {
    fn from(error: BlueprintError) -> Self {
        Self::new(ValidationKind::Blueprint, error.span, error.message)
    }
}
impl From<ValidationIssue> for BlueprintError {
    fn from(issue: ValidationIssue) -> Self {
        invalid(issue.span, issue.message)
    }
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            max_nodes: 4096,
            max_depth: 64,
            max_for_items: 512,
            max_bindings: 4096,
            max_computed: 128,
            max_expr_ops: 128,
            max_string_bytes: 16 * 1024,
            max_patch_ops_per_batch: 128,
        }
    }
}
impl SandboxLimits {
    pub(crate) fn check(self, kind: SandboxLimit, count: usize, span: Span) -> Checked<()> {
        let limit = match kind {
            SandboxLimit::Nodes => self.max_nodes,
            SandboxLimit::Depth => self.max_depth,
            SandboxLimit::ForItems => self.max_for_items,
            SandboxLimit::Bindings => self.max_bindings,
            SandboxLimit::Computed => self.max_computed,
            SandboxLimit::ExprOps => self.max_expr_ops,
            SandboxLimit::StringBytes => self.max_string_bytes,
            SandboxLimit::PatchOpsPerBatch => self.max_patch_ops_per_batch,
        };
        (count <= limit).then_some(()).ok_or_else(|| {
            ValidationIssue::new(
                ValidationKind::Limit(kind),
                span,
                format!("{kind:?} limit of {limit} exceeded"),
            )
        })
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

    fn contains(self, tag: Self) -> bool {
        self.0 & tag.0 != 0
    }

    fn allows(self, tag: &str) -> bool {
        self.contains(match tag {
            "box" | "scroll_view" | "scroll-view" | "toggle" | "drag_number" | "dropdown"
            | "tree_view" | "tabs" => Self::BOX,
            "text" | "button" | "text_input" | "text-input" => Self::TEXT,
            "sprite" | "nine_slice" => Self::SPRITE,
            "viewport" => Self::VIEWPORT,
            "custom" => Self::CUSTOM,
            _ => return false,
        })
    }
}
impl Default for SandboxTags {
    fn default() -> Self {
        Self::BOX | Self::TEXT | Self::SPRITE
    }
}
impl BitOr for SandboxTags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl SandboxPolicy {
    /// Grants the given namespace. Host paths and actions require their own grants.
    pub fn for_mount(namespace: MountId) -> Self {
        Self {
            allowed_namespaces: FxHashSet::from_iter([namespace]),
            ..Self::default()
        }
    }

    /// Gives host-owned editors the ordinary authoring privileges of a trusted mount.
    /// Existing sandboxed mounts continue to use their original policy.
    pub fn trusted() -> Self {
        Self {
            trusted: true,
            ..Self::default()
        }
    }
}

impl Sandbox {
    fn new(policy: &SandboxPolicy, namespace: Option<&MountId>) -> Checked<Option<Self>> {
        if policy.trusted {
            return Ok(None);
        }
        let namespace = namespace
            .filter(|id| {
                id.0.split_once('.').is_some_and(|(kind, name)| {
                    matches!(kind, "mod" | "ai") && namespace_segment(name)
                }) && policy.allowed_namespaces.contains(id)
            })
            .ok_or_else(|| {
                ValidationIssue::new(
                    ValidationKind::Namespace,
                    Span::default(),
                    "mount namespace is not allowed",
                )
            })?;
        Ok(Some(Self {
            policy: Arc::new(policy.clone()),
            namespace: namespace.clone(),
        }))
    }

    pub(crate) fn access(
        &self,
        store: &DataStore,
        name: &str,
        origin: PathOrigin,
        write: bool,
        span: Span,
    ) -> Checked<()> {
        use PathOrigin::*;
        let visible = store.find_path(name).is_none_or(|id| {
            store.origin(id) == Some(origin) && store.privacy(id) != Some(PathPrivacy::Secret)
        });
        let allowed = match origin {
            Host => {
                !name.starts_with("mod.")
                    && !name.starts_with("ai.")
                    && self.policy.readable_host_paths.contains(name)
                    && (!write || self.policy.writable_host_paths.contains(name))
            }
            Local => self.namespace.contains(name),
            Token => !write && (self.namespace.contains(name) || is_system_token(name)),
        };
        let kind = if write {
            ValidationKind::WritePath
        } else {
            ValidationKind::ReadPath
        };
        (visible && allowed).then_some(()).ok_or_else(|| {
            ValidationIssue::new(kind, span, format!("path `{name}` is not accessible"))
        })
    }

    pub(crate) fn action(&self, name: &str, span: Span) -> Checked<SmolStr> {
        let name = if namespace_segment(name) {
            self.namespace.qualify(name)
        } else {
            name.into()
        };
        let allowed = self.namespace.contains(&name)
            && name.split('.').all(namespace_segment)
            && self.policy.allowed_actions.contains_key(&name);
        allowed.then_some(name).ok_or_else(|| {
            ValidationIssue::new(ValidationKind::Action, span, "action is not allowed")
        })
    }

    pub(crate) fn validate(&self, source: &UiBlueprint, store: &DataStore) -> Checked<()> {
        self.shape(source)?;
        let mut locals = FxHashSet::default();
        for node in &source.declarations {
            match node.tag.as_str() {
                "state" | "computed" => {
                    locals.insert(source.qualified(node)?.into_owned());
                }
                "extern" => self.access(store, node.name()?, PathOrigin::Host, false, node.span)?,
                _ => {}
            }
        }
        let manifest = source.extract_manifest()?;
        for (paths, write) in [(&manifest.read_paths, false), (&manifest.write_paths, true)] {
            for entry in paths {
                let name = entry.name.as_str();
                let (path, origin) = if is_system_token(name) {
                    (entry.name.clone(), PathOrigin::Token)
                } else if token_path(name) {
                    (self.namespace.qualify(name), PathOrigin::Token)
                } else if locals.contains(name) {
                    (self.namespace.qualify(name), PathOrigin::Local)
                } else {
                    (entry.name.clone(), PathOrigin::Host)
                };
                self.access(store, &path, origin, write, entry.span)?;
            }
        }
        for entry in manifest.actions {
            self.action(&entry.name, entry.span)?;
        }
        Ok(())
    }

    fn shape(&self, source: &UiBlueprint) -> Checked<()> {
        let limits = self.policy.limits;
        limits.check(
            SandboxLimit::Computed,
            source.declarations("computed").count(),
            Span::default(),
        )?;
        self.scan(&source.declarations, 1, false, &mut 0, &mut 0)
    }

    fn scan(
        &self,
        nodes: &[Node],
        depth: usize,
        elements: bool,
        count: &mut usize,
        bindings: &mut usize,
    ) -> Checked<()> {
        let limits = self.policy.limits;
        let tags = self.policy.allowed_tags;
        for node in nodes {
            *count += 1;
            limits.check(SandboxLimit::Nodes, *count, node.span)?;
            limits.check(SandboxLimit::Depth, depth, node.span)?;
            limits.check(SandboxLimit::StringBytes, node.tag.len(), node.span)?;
            let flow = matches!(node.tag.as_str(), "if" | "for" | "slot" | "use");
            let material = if elements && !flow {
                node.entries
                    .iter()
                    .any(|entry| matches!(entry.field(), "material" | "bind:material"))
            } else {
                node.tag == "style"
                    && node
                        .children
                        .iter()
                        .any(|property| property.tag == "material")
            };
            if (material && !tags.contains(SandboxTags::CUSTOM))
                || (elements && !flow && !tags.allows(&node.tag))
            {
                return Err(ValidationIssue::new(
                    ValidationKind::Tag,
                    node.span,
                    "tag or material capability is not allowed",
                ));
            }
            limits.check(SandboxLimit::Nodes, node.entries.len(), node.span)?;
            for entry in node.entries.iter() {
                for text in [&entry.name, &entry.annotation].into_iter().flatten() {
                    limits.check(SandboxLimit::StringBytes, text.len(), entry.span)?;
                }
                let bytes = match &entry.value {
                    PropExpr::Literal(value) => {
                        limits.value(value, depth, count, entry.span)?;
                        continue;
                    }
                    PropExpr::Asset(uri) => uri.as_str().len(),
                    PropExpr::Binding(text)
                    | PropExpr::Expression(text)
                    | PropExpr::Localize(text)
                    | PropExpr::Token(text) => {
                        *bindings += 1;
                        limits.check(SandboxLimit::Bindings, *bindings, entry.span)?;
                        text.len()
                    }
                    PropExpr::Compiled(_) => {
                        return Err(invalid(entry.span, "expected a source expression").into());
                    }
                };
                limits.check(SandboxLimit::StringBytes, bytes, entry.span)?;
            }
            self.scan(
                &node.children,
                depth + 1,
                elements || node.tag == "template",
                count,
                bindings,
            )?;
        }
        Ok(())
    }
}
impl SandboxLimits {
    fn value(self, value: &UiValue, depth: usize, count: &mut usize, span: Span) -> Checked<()> {
        match value {
            UiValue::Str(text) => self.check(SandboxLimit::StringBytes, text.len(), span),
            UiValue::List(values) => self.values(values.iter(), depth + 1, count, span),
            UiValue::Object(fields) => {
                self.check(SandboxLimit::Nodes, fields.len(), span)?;
                for key in fields.keys() {
                    self.check(SandboxLimit::StringBytes, key.len(), span)?;
                }
                self.values(fields.values(), depth + 1, count, span)
            }
            _ => Ok(()),
        }
    }
    fn values<'a>(
        self,
        children: impl Iterator<Item = &'a UiValue>,
        depth: usize,
        count: &mut usize,
        span: Span,
    ) -> Checked<()> {
        for value in children {
            *count += 1;
            self.check(SandboxLimit::Depth, depth, span)?;
            self.check(SandboxLimit::Nodes, *count, span)?;
            self.value(value, depth, count, span)?;
        }
        Ok(())
    }
}

impl BlueprintDraft {
    pub fn new(source: UiBlueprint) -> Self {
        Self {
            source: Arc::new(source),
        }
    }

    pub fn from_mounted(mounted: &MountedBlueprint) -> Self {
        Self {
            source: mounted.source().clone(),
        }
    }

    pub fn source(&self) -> &UiBlueprint {
        &self.source
    }

    pub fn mount(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        template: &str,
        namespace: Option<MountId>,
        policy: &SandboxPolicy,
    ) -> Result<MountedBlueprint, Vec<ValidationIssue>> {
        Sandbox::new(policy, namespace.as_ref())
            .and_then(|sandbox| {
                mount_draft(
                    tree,
                    store,
                    self.source.clone(),
                    template,
                    namespace,
                    sandbox,
                )
            })
            .map_err(|issue| vec![issue])
    }

    pub fn apply(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        policy: &SandboxPolicy,
        ops: impl IntoIterator<Item = PatchOp>,
    ) -> Result<(), Vec<ValidationIssue>> {
        self.stage(tree, store, mounted, policy, ops)
            .map_err(|issue| vec![issue])
    }

    fn stage(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        policy: &SandboxPolicy,
        ops: impl IntoIterator<Item = PatchOp>,
    ) -> Checked<()> {
        if !Arc::ptr_eq(&self.source, mounted.source()) {
            return Err(ValidationIssue::new(
                ValidationKind::StaleDraft,
                Span::default(),
                "draft source has changed",
            ));
        }
        let sandbox = match mounted.sandbox() {
            Some(sandbox) => Some(sandbox.clone()),
            None => Sandbox::new(policy, mounted.namespace())?,
        };
        let mut candidate = self.source.clone();
        let mut writes = FxHashSet::default();
        for (index, op) in ops.into_iter().enumerate() {
            if let Some(sandbox) = &sandbox {
                sandbox.policy.limits.check(
                    SandboxLimit::PatchOpsPerBatch,
                    index + 1,
                    Span::default(),
                )?;
            }
            edit(Arc::make_mut(&mut candidate), op, &mut writes)?;
            if let Some(sandbox) = &sandbox {
                sandbox.shape(&candidate)?;
            }
        }
        if !Arc::ptr_eq(&candidate, &self.source) {
            patch_draft(tree, store, mounted, candidate.clone(), sandbox, &writes)?;
            self.source = candidate;
        }
        Ok(())
    }
}

fn edit(source: &mut UiBlueprint, op: PatchOp, writes: &mut FxHashSet<SmolStr>) -> Checked<()> {
    match op {
        PatchOp::UpsertNode { parent, node } => {
            let path = find(source, &parent)?;
            let (name, span) = (key(&node).map(SmolStr::new), node.span);
            let existing = |old: &Node| {
                name.as_deref()
                    .map_or(span != Span::default() && old.span == span, |keyed| {
                        key(old) == Some(keyed)
                    })
            };
            upsert(children(&mut source.declarations, &path), existing, node);
        }
        PatchOp::UpdateProps { target, props } => {
            let path = find(source, &target)?;
            let (&index, parents) = path.split_last().expect("node address");
            let node = &mut children(&mut source.declarations, parents)[index];
            let names: FxHashSet<_> = props.iter().map(|entry| &entry.name).collect();
            let mut merged: Vec<_> = node
                .entries
                .iter()
                .filter(|entry| !names.contains(&entry.name))
                .cloned()
                .collect();
            merged.extend(props);
            node.entries = merged.into();
        }
        PatchOp::RemoveNode { target } => {
            let path = find(source, &target)?;
            let (&index, parents) = path.split_last().expect("node address");
            children(&mut source.declarations, parents).remove(index);
        }
        PatchOp::UpsertStyle { style } => {
            if style.tag != "style" {
                return Err(invalid(style.span, "expected a style declaration").into());
            }
            let selector = style.name()?.to_owned();
            let file = style.span.file_id;
            upsert(
                &mut source.declarations,
                |old| {
                    old.tag == "style"
                        && old.span.file_id == file
                        && old.name().ok() == Some(&selector)
                },
                style,
            );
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

fn key(node: &Node) -> Option<&str> {
    node.text("id")
        .or_else(|| node.text("key").filter(|_| node.tag != "for"))
}

fn find(source: &UiBlueprint, target: &NodeAddress) -> Checked<Vec<usize>> {
    fn walk(
        source: &UiBlueprint,
        nodes: &[Node],
        target: &NodeAddress,
        path: &mut Vec<usize>,
        found: &mut Option<Vec<usize>>,
    ) -> Checked<()> {
        for (index, node) in nodes.iter().enumerate() {
            let declaration = path.is_empty();
            path.push(index);
            let matches = match target {
                NodeAddress::Template(name) => {
                    declaration
                        && node.tag == "template"
                        && source.qualified(node)?.as_ref() == name.as_str()
                }
                NodeAddress::Key(name) => !declaration && key(node) == Some(name),
                NodeAddress::SourceSpan(span) => !declaration && *span == node.span,
            };
            if matches && found.replace(path.clone()).is_some() {
                return Err(ValidationIssue::new(
                    ValidationKind::Address,
                    node.span,
                    "ambiguous node address",
                ));
            }
            if !declaration || node.tag == "template" {
                walk(source, &node.children, target, path, found)?;
            }
            path.pop();
        }
        Ok(())
    }
    let mut found = None;
    walk(
        source,
        &source.declarations,
        target,
        &mut Vec::new(),
        &mut found,
    )?;
    let span = match target {
        NodeAddress::SourceSpan(span) => *span,
        _ => Span::default(),
    };
    found.ok_or_else(|| ValidationIssue::new(ValidationKind::Address, span, "unknown node address"))
}

fn children<'a>(nodes: &'a mut Vec<Node>, path: &[usize]) -> &'a mut Vec<Node> {
    path.iter()
        .fold(nodes, |nodes, &index| &mut nodes[index].children)
}

fn upsert(nodes: &mut Vec<Node>, matches: impl FnMut(&Node) -> bool, node: Node) {
    if let Some(index) = nodes.iter().position(matches) {
        nodes[index] = node;
    } else {
        nodes.push(node);
    }
}

fn definition(source: &mut UiBlueprint, path: &str, tag: &str, value: PropExpr) -> Checked<()> {
    let span = Span::default();
    if !path.split('.').all(namespace_segment) || token_path(path) {
        return Err(invalid(span, "expected a local path name").into());
    }
    let entry = |value| BlueprintEntry {
        name: None,
        value,
        annotation: None,
        span,
    };
    let node = Node {
        tag: tag.into(),
        entries: Arc::from([
            entry(PropExpr::Literal(UiValue::Str(path.into()))),
            entry(value),
        ]),
        children: Vec::new(),
        span,
    };
    upsert(
        &mut source.declarations,
        |old| {
            matches!(old.tag.as_str(), "state" | "computed")
                && old.span.file_id == 0
                && old.name().ok() == Some(path)
        },
        node,
    );
    Ok(())
}
