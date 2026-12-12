//! Bounded, transactional edits to declarative UI sources.

use crate::{
    BlueprintEntry, BlueprintError, BlueprintNode as Node, DataStore, MountId, PathOrigin,
    PathPrivacy, PropExpr, SourceSpan as Span, SymbolKind, UiBlueprint, UiValue,
    asset::{AssetUri, PackageRoots, binding_uri, valid_scheme},
    blueprint::{SourceSpanWire, invalid, namespace_segment},
    macros::{accessors, data_records},
    patch::{
        CompiledModule, CustomTagSpec, MountOptions, MountedBlueprint, canonical_property, is_flow,
        mount_internal, patch_draft,
    },
    schema::builtin_tag,
    value::{is_asset_path, is_system_token, token_path},
};
use fret_core::UiTree;
use fret_syntax::ParseLimits;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::{fmt, num::NonZeroU32, ops::BitOr, sync::Arc};

data_records! {
    [Clone, Copy, PartialEq, Eq] pub enum SandboxLimit {
        Nodes, Depth, ForItems, Bindings, Computed, ExprOps, StringBytes, PatchOpsPerBatch, EventOps,
        StyleRules, RulesPerBucket, VisualSubscribers, Keyframes, AttributeOwners, Overlays, Timers,
    }
    /// Bounds source nodes and entries, expanded visits, expression work, and individual strings.
    [Clone, Copy, PartialEq, Eq] pub struct SandboxLimits {
        pub max_nodes: usize, pub max_depth: usize, pub max_for_items: usize, pub max_bindings: usize,
        pub max_computed: usize, pub max_expr_ops: usize, pub max_string_bytes: usize, pub max_patch_ops_per_batch: usize,
        pub max_event_ops: usize,
        /// Total authored style rules across the base sheet, themes, and cascade layers.
        pub max_style_rules: usize,
        /// Distinct rule candidates per cascade index bucket.
        pub max_rules_per_bucket: usize,
        /// Outgoing visual projection edges per source node.
        pub max_visual_subscribers: usize,
        /// Total authored `at` stops across all keyframe timelines.
        pub max_keyframes: usize,
        /// Maximum number of nodes with private style fact contributions.
        pub max_attribute_owners: usize,
        /// Simultaneous overlay presentations, including retained visual exits.
        pub max_overlays: usize,
        /// Simultaneous scheduled interaction timers.
        pub max_timers: usize,
        /// Per-mount GPU compositing ceilings for restricted content.
        pub gpu: GpuAdmissionLimits,
    }
    [Clone, Copy, PartialEq, Eq] pub struct GpuAdmissionLimits {
        pub max_isolated_layers: u32,
        pub max_nesting_depth: u32,
        pub max_backdrop_blurs: u32,
        /// Maximum effective radius in physical pixels, before downsampling.
        pub max_blur_radius: u32,
        pub max_clip_paths: u32,
        /// Maximum aggregate offscreen samples in units of 1,000,000 samples.
        pub max_offscreen_megapixels: u32,
    }
    /// Host-proved upper bound for the candidate surface's compositing attachments.
    [Clone, Copy, PartialEq] pub struct GpuSurfaceBounds {
        /// Maximum allocated width and height, including renderer bucket rounding,
        /// retained textures, and the full-size scene copy.
        pub attachment_extent: [u32; 2],
        /// Upper bound on the renderer's physical pixels per logical pixel.
        pub max_scale: f32,
        /// Upper bound on samples per pixel, including temporary attachments.
        pub max_samples_per_pixel: NonZeroU32,
    }
    [Clone, Copy, PartialEq, Eq] pub enum GpuAdmissionResource {
        IsolatedLayers, NestingDepth, BackdropBlurs, BlurRadius, ClipPaths, OffscreenSamples,
    }
    #[non_exhaustive]
    [Clone, PartialEq, Eq] pub enum ValidationKind {
        Limit(SandboxLimit), Namespace, Tag, ReadPath, WritePath, Action, Asset, Address, StaleDraft, Unmounted, MissingNode, Blueprint,
        Arithmetic(crate::expr::EvalFault),
        GpuLimit(GpuAdmissionResource), GpuBoundsUnproved,
        ControlAttachment(Box<crate::schema::ControlAttachError>),
    }
    [Clone, PartialEq, Eq] pub struct ValidationIssue {
        pub kind: ValidationKind, pub span: Span, pub message: String,
    }
    /// An action the host can dispatch after obtaining any required confirmation.
    [Clone, Default] pub struct ActionPermission { pub confirmation: Option<SmolStr>, }
    /// Capabilities apply to a single mount.
    [Clone, Default, PartialEq] pub struct SandboxPolicy {
        pub limits: SandboxLimits, pub allowed_tags: SandboxTags, parse_limits: ParseLimits, allowed_namespaces: FxHashSet<MountId>,
        /// Required when the candidate needs offscreen attachments. The host must
        /// re-admit before presenting outside these bounds.
        pub gpu_surface: Option<GpuSurfaceBounds>,
        readable_host_paths: Grants, writable_host_paths: Grants,
        allowed_actions: Grants, action_prompts: Grants<SmolStr>,
        /// Canonical local and package-qualified assets granted to this mount.
        allowed_assets: Grants, allowed_schemes: FxHashSet<SmolStr>, trusted: bool,
    }
    /// Explicit trust profile for mounting, loading, or reloading a blueprint in a `UiTree`.
    ///
    /// First-party signed `.fretb` or host-owned mounts use [`MountProfile::Trusted`] to avoid
    /// per-frame ACL, fuel, or GPU-admission prepass overhead while keeping `< 1ns` generational
    /// checks unconditionally active. Untrusted Mods use [`MountProfile::Sandboxed`], enforcing
    /// their [`SandboxPolicy`] inside the same `UiTree`.
    #[non_exhaustive]
    [Clone, Default] pub enum MountProfile {
        /// First-party trusted mount with zero per-frame sandbox overhead.
        #[default]
        Trusted,
        /// Untrusted or restricted mount enforced by the supplied [`SandboxPolicy`].
        Sandboxed(Box<SandboxPolicy>),
    }
    [Clone, PartialEq, Eq, Serialize, Deserialize] pub enum NodeAddress {
        Template(SmolStr), Key(SmolStr), SourceSpan(#[serde(with = "SourceSpanWire")] Span),
        Anchor { file_id: u32, name: SmolStr },
    }
    #[non_exhaustive]
    [Clone, PartialEq, Serialize, Deserialize] pub enum PatchOp {
        UpsertNode { parent: NodeAddress, node: Node },
        UpdateProps { target: NodeAddress, props: Vec<BlueprintEntry> },
        RemoveNode { target: NodeAddress },
        UpsertStyle { style: Node },
        SetLocalState { path: SmolStr, value: UiValue },
        SetComputed { path: SmolStr, expression: SmolStr },
    }
    /// An editable source snapshot. A successful batch advances it to the new mounted source.
    [Clone] pub struct BlueprintDraft { source: Arc<UiBlueprint>, }
    [Clone, PartialEq] pub(crate) struct Sandbox { pub policy: Arc<SandboxPolicy>, pub namespace: MountId, }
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
    pub(crate) fn issue(kind: ValidationKind, span: Span, message: impl Into<String>) -> ValidationIssue =
        ValidationIssue { kind, span, message: message.into() };
}
impl SandboxLimit {
    accessors! {
        pub(crate) fn issue(self, max: usize, span: Span) -> ValidationIssue =
            issue(ValidationKind::Limit(self), span, format!("{self:?} limit of {max} exceeded"));
    }
}
impl From<BlueprintError> for ValidationIssue {
    fn from(error: BlueprintError) -> Self {
        let kind = error
            .control
            .map_or(ValidationKind::Blueprint, ValidationKind::ControlAttachment);
        issue(kind, error.span, error.message)
    }
}
impl From<ValidationIssue> for BlueprintError {
    fn from(issue: ValidationIssue) -> Self {
        match issue.kind {
            ValidationKind::ControlAttachment(error) => (*error).into(),
            _ => invalid(issue.span, issue.message),
        }
    }
}
impl Default for SandboxLimits {
    accessors! {
        fn default() -> Self = Self {
            max_nodes: 4096, max_depth: 64, max_for_items: 512, max_bindings: 4096,
            max_computed: 128, max_expr_ops: 128, max_string_bytes: 16 * 1024, max_patch_ops_per_batch: 128, max_event_ops: 32,
            max_style_rules: 256, max_rules_per_bucket: 256, max_visual_subscribers: 64,
            max_keyframes: 256, max_attribute_owners: 4096,
            max_overlays: 16, max_timers: 32, gpu: GpuAdmissionLimits::default(),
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
                SandboxLimit::StyleRules => self.max_style_rules, SandboxLimit::Keyframes => self.max_keyframes,
                SandboxLimit::RulesPerBucket => self.max_rules_per_bucket,
                SandboxLimit::VisualSubscribers => self.max_visual_subscribers,
                SandboxLimit::AttributeOwners => self.max_attribute_owners,
                SandboxLimit::Overlays => self.max_overlays, SandboxLimit::Timers => self.max_timers,
            };
            (count <= limit).then_some(()).ok_or_else(|| kind.issue(limit, span))
        };
    }
}

impl Default for GpuAdmissionLimits {
    fn default() -> Self {
        Self {
            max_isolated_layers: 128,
            max_nesting_depth: 32,
            max_backdrop_blurs: 64,
            max_blur_radius: 512,
            max_clip_paths: 64,
            max_offscreen_megapixels: 64,
        }
    }
}

impl GpuAdmissionLimits {
    fn intersect(self, other: Self) -> Self {
        Self {
            max_isolated_layers: self.max_isolated_layers.min(other.max_isolated_layers),
            max_nesting_depth: self.max_nesting_depth.min(other.max_nesting_depth),
            max_backdrop_blurs: self.max_backdrop_blurs.min(other.max_backdrop_blurs),
            max_blur_radius: self.max_blur_radius.min(other.max_blur_radius),
            max_clip_paths: self.max_clip_paths.min(other.max_clip_paths),
            max_offscreen_megapixels: self
                .max_offscreen_megapixels
                .min(other.max_offscreen_megapixels),
        }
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
        fn contains(self, tag: Self) -> bool = tag != Self::NONE && self.0 & tag.0 == tag.0;
    }

    pub(crate) fn require_material(self, span: Span) -> Checked<()> {
        self.contains(Self::CUSTOM).then_some(()).ok_or_else(|| {
            issue(
                ValidationKind::Tag,
                span,
                "material capability is not allowed",
            )
        })
    }
}
impl Default for SandboxTags {
    accessors! { fn default() -> Self = Self::BOX | Self::TEXT | Self::SPRITE; }
}
impl BitOr for SandboxTags {
    type Output = Self;
    accessors! { fn bitor(self, rhs: Self) -> Self = Self(self.0 | rhs.0); }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Grants<T = ()> {
    exact: FxHashMap<SmolStr, T>,
    prefixes: FxHashMap<SmolStr, T>,
}

impl<T> Grants<T> {
    fn matching_prefix(&self, name: &str, separator: char) -> Option<&T> {
        std::iter::once(name)
            .chain(name.rmatch_indices(separator).map(|(end, _)| &name[..end]))
            .find_map(|prefix| self.prefixes.get(prefix))
    }

    fn matching(&self, name: &str, separator: char) -> Option<&T> {
        self.exact
            .get(name)
            .or_else(|| self.matching_prefix(name, separator))
    }
}

impl Grants {
    fn intersect(&self, other: &Self, separator: char) -> Self {
        Self {
            exact: [(self, other), (other, self)]
                .into_iter()
                .flat_map(|(grants, filter)| {
                    grants
                        .exact
                        .keys()
                        .filter(move |name| filter.matching(name, separator).is_some())
                })
                .map(|name| (name.clone(), ()))
                .collect(),
            prefixes: [(self, other), (other, self)]
                .into_iter()
                .flat_map(|(grants, filter)| {
                    grants
                        .prefixes
                        .keys()
                        .filter(move |prefix| filter.matching_prefix(prefix, separator).is_some())
                })
                .map(|prefix| (prefix.clone(), ()))
                .collect(),
        }
    }
}

fn dotted_prefix(prefix: SmolStr) -> Option<SmolStr> {
    let path = prefix.strip_suffix('.').unwrap_or(&prefix);
    if !path.split('.').all(namespace_segment) {
        return None;
    }
    Some(if path.len() == prefix.len() {
        prefix
    } else {
        path.into()
    })
}

fn update_prompt(
    prompts: &mut FxHashMap<SmolStr, SmolStr>,
    name: SmolStr,
    permission: ActionPermission,
) {
    if let Some(prompt) = permission.confirmation {
        prompts.insert(name, prompt);
    } else {
        prompts.remove(&name);
    }
}

impl SandboxPolicy {
    /// Bounds source parsing and computed replacement fragments.
    pub fn with_parse_limits(mut self, limits: ParseLimits) -> Self {
        self.parse_limits = limits;
        self
    }

    pub(crate) fn parse_limits(&self) -> ParseLimits {
        ParseLimits {
            max_depth: self.parse_limits.max_depth.min(self.limits.max_depth),
            ..self.parse_limits
        }
    }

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
        self.readable_host_paths.exact.insert(path.into(), ());
        self
    }

    pub fn allow_write(&mut self, path: impl Into<SmolStr>) -> &mut Self {
        self.writable_host_paths.exact.insert(path.into(), ());
        self
    }

    /// Grants reads on the supplied host path and its dot-separated descendants.
    pub fn allow_read_prefix(&mut self, prefix: impl Into<SmolStr>) -> &mut Self {
        if let Some(prefix) = dotted_prefix(prefix.into()) {
            self.readable_host_paths.prefixes.insert(prefix, ());
        }
        self
    }

    /// Grants writes on the supplied host path and its descendants. Reads still need a grant.
    pub fn allow_write_prefix(&mut self, prefix: impl Into<SmolStr>) -> &mut Self {
        if let Some(prefix) = dotted_prefix(prefix.into()) {
            self.writable_host_paths.prefixes.insert(prefix, ());
        }
        self
    }

    pub fn allow_action(
        &mut self,
        name: impl Into<SmolStr>,
        permission: ActionPermission,
    ) -> &mut Self {
        let name = name.into();
        self.allowed_actions.exact.insert(name.clone(), ());
        update_prompt(&mut self.action_prompts.exact, name, permission);
        self
    }

    /// Grants an action name and its dot-separated descendants within the mount namespace.
    /// Confirmation can come from any matching grant, with exact prompts taking precedence.
    pub fn allow_action_prefix(
        &mut self,
        prefix: impl Into<SmolStr>,
        permission: ActionPermission,
    ) -> &mut Self {
        if let Some(prefix) = dotted_prefix(prefix.into()) {
            self.allowed_actions.prefixes.insert(prefix.clone(), ());
            update_prompt(&mut self.action_prompts.prefixes, prefix, permission);
        }
        self
    }

    /// Grants an exact canonical local or package-qualified asset URI.
    pub fn allow_asset(&mut self, uri: impl Into<SmolStr>) -> &mut Self {
        let uri = uri.into();
        if AssetUri::new(&uri).is_ok_and(|canonical| {
            canonical.scheme().is_none() && canonical.as_str() == uri.as_str()
        }) {
            self.allowed_assets.exact.insert(uri, ());
        }
        self
    }

    /// Grants a canonical local or package-qualified path and its slash-separated descendants.
    /// Scheme-qualified assets require a separate scheme grant.
    pub fn allow_asset_prefix(&mut self, prefix: impl Into<SmolStr>) -> &mut Self {
        let prefix = prefix.into();
        let path = prefix.strip_suffix('/').unwrap_or(&prefix);
        if AssetUri::new(path).is_ok_and(|uri| uri.scheme().is_none() && uri.as_str() == path)
            || path.starts_with('@')
                && !path.contains('/')
                && PackageRoots::new().insert(path).is_ok()
        {
            self.allowed_assets.prefixes.insert(path.into(), ());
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
        let canonical = AssetUri::new(uri)
            .ok()
            .filter(|canonical| canonical.as_str() == uri)
            .ok_or_else(|| {
                issue(
                    ValidationKind::Asset,
                    span,
                    format!("invalid asset `{uri}`"),
                )
            })?;
        if let Some(scheme) = canonical.scheme() {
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
            .matching(uri, '/')
            .is_some()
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

impl SandboxPolicy {
    /// Computes the monotonic intersection of `self` and `policy` (never widening grants,
    /// raising limits, or weakening proven GPU surface worst-case bounds).
    pub(crate) fn intersect_policy(&self, policy: &SandboxPolicy) -> SandboxPolicy {
        let mut next = self.clone();
        next.trusted = false;
        next.allowed_namespaces
            .retain(|namespace| policy.allowed_namespaces.contains(namespace));
        next.allowed_tags = SandboxTags(next.allowed_tags.0 & policy.allowed_tags.0);
        next.readable_host_paths = next
            .readable_host_paths
            .intersect(&policy.readable_host_paths, '.');
        next.writable_host_paths = next
            .writable_host_paths
            .intersect(&policy.writable_host_paths, '.');
        next.allowed_assets = next.allowed_assets.intersect(&policy.allowed_assets, '/');
        next.allowed_schemes
            .retain(|scheme| policy.allowed_schemes.contains(scheme));
        next.allowed_actions = next.allowed_actions.intersect(&policy.allowed_actions, '.');
        next.action_prompts
            .exact
            .extend(policy.action_prompts.exact.clone());
        next.action_prompts
            .prefixes
            .extend(policy.action_prompts.prefixes.clone());
        next.parse_limits = intersect_parse_limits(next.parse_limits, policy.parse_limits);
        next.gpu_surface = match (next.gpu_surface, policy.gpu_surface) {
            (Some(prev), Some(curr)) => Some(GpuSurfaceBounds {
                attachment_extent: [
                    prev.attachment_extent[0].max(curr.attachment_extent[0]),
                    prev.attachment_extent[1].max(curr.attachment_extent[1]),
                ],
                max_scale: prev.max_scale.max(curr.max_scale),
                max_samples_per_pixel: prev.max_samples_per_pixel.max(curr.max_samples_per_pixel),
            }),
            (Some(prev), None) => Some(prev),
            (None, _) => None,
        };
        let SandboxLimits {
            max_nodes,
            max_depth,
            max_for_items,
            max_bindings,
            max_computed,
            max_expr_ops,
            max_string_bytes,
            max_patch_ops_per_batch,
            max_event_ops,
            max_style_rules,
            max_rules_per_bucket,
            max_visual_subscribers,
            max_keyframes,
            max_attribute_owners,
            max_overlays,
            max_timers,
            gpu,
        } = policy.limits;
        let previous = &mut next.limits;
        previous.max_nodes = previous.max_nodes.min(max_nodes);
        previous.max_depth = previous.max_depth.min(max_depth);
        previous.max_for_items = previous.max_for_items.min(max_for_items);
        previous.max_bindings = previous.max_bindings.min(max_bindings);
        previous.max_computed = previous.max_computed.min(max_computed);
        previous.max_expr_ops = previous.max_expr_ops.min(max_expr_ops);
        previous.max_string_bytes = previous.max_string_bytes.min(max_string_bytes);
        previous.max_patch_ops_per_batch = previous
            .max_patch_ops_per_batch
            .min(max_patch_ops_per_batch);
        previous.max_event_ops = previous.max_event_ops.min(max_event_ops);
        previous.max_style_rules = previous.max_style_rules.min(max_style_rules);
        previous.max_rules_per_bucket = previous.max_rules_per_bucket.min(max_rules_per_bucket);
        previous.max_visual_subscribers =
            previous.max_visual_subscribers.min(max_visual_subscribers);
        previous.max_keyframes = previous.max_keyframes.min(max_keyframes);
        previous.max_attribute_owners = previous.max_attribute_owners.min(max_attribute_owners);
        previous.max_overlays = previous.max_overlays.min(max_overlays);
        previous.max_timers = previous.max_timers.min(max_timers);
        previous.gpu = previous.gpu.intersect(gpu);
        next
    }
}

impl MountProfile {
    /// Creates a trusted first-party mount profile.
    pub fn trusted() -> Self {
        Self::Trusted
    }

    /// Creates a sandboxed mount profile, forcing untrusted enforcement even if `policy`
    /// had been initialized with [`SandboxPolicy::trusted`].
    pub fn sandboxed(mut policy: SandboxPolicy) -> Self {
        policy.trusted = false;
        Self::Sandboxed(Box::new(policy))
    }

    /// Reports whether this profile mounts without sandbox restrictions.
    pub fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted)
    }

    /// Returns the active sandbox policy for restricted mounts, or `None` for trusted mounts.
    pub fn sandbox_policy(&self) -> Option<&SandboxPolicy> {
        match self {
            Self::Trusted => None,
            Self::Sandboxed(policy) => Some(policy),
        }
    }

    /// Converts this profile into the equivalent [`SandboxPolicy`] representation.
    pub fn to_sandbox_policy(&self) -> SandboxPolicy {
        match self {
            Self::Trusted => SandboxPolicy::trusted(),
            Self::Sandboxed(policy) => {
                let mut cloned = (**policy).clone();
                cloned.trusted = false;
                cloned
            }
        }
    }

    /// Monotonically tightens `self` with `next`.
    ///
    /// A [`MountProfile::Sandboxed`] profile never weakens back to [`MountProfile::Trusted`],
    /// and two sandboxed profiles combine via strict monotonic policy intersection.
    pub fn tightened(&self, next: &Self) -> Self {
        match (self, next) {
            (Self::Trusted, Self::Trusted) => Self::Trusted,
            (Self::Trusted, Self::Sandboxed(curr)) => Self::sandboxed((**curr).clone()),
            (Self::Sandboxed(prev), Self::Trusted) => Self::sandboxed((**prev).clone()),
            (Self::Sandboxed(prev), Self::Sandboxed(curr)) => {
                Self::Sandboxed(Box::new(prev.intersect_policy(curr)))
            }
        }
    }
}

impl From<SandboxPolicy> for MountProfile {
    fn from(policy: SandboxPolicy) -> Self {
        if policy.trusted {
            Self::Trusted
        } else {
            Self::Sandboxed(Box::new(policy))
        }
    }
}

impl MountedBlueprint {
    /// Returns the policy that must authorize source reads when reloading a sandboxed mount.
    pub fn sandbox_policy(&self) -> Option<&SandboxPolicy> {
        Some(&self.sandbox()?.policy)
    }

    /// Returns the active trust profile for this mount.
    pub fn mount_profile(&self) -> MountProfile {
        match self.sandbox() {
            None => MountProfile::Trusted,
            Some(sandbox) => MountProfile::sandboxed(sandbox.policy.as_ref().clone()),
        }
    }
}

impl Sandbox {
    pub(crate) fn for_bundle(
        previous: Option<&Self>,
        policy: Option<&SandboxPolicy>,
        namespace: Option<&MountId>,
    ) -> Checked<Option<Self>> {
        if let Some(previous) = previous {
            if namespace.is_some_and(|namespace| namespace != &previous.namespace) {
                return Err(issue(
                    ValidationKind::Namespace,
                    Span::default(),
                    "a restricted mount cannot change namespace",
                ));
            }
            return policy
                .filter(|policy| *policy != previous.policy.as_ref())
                .map_or_else(
                    || Ok(Some(previous.clone())),
                    |policy| previous.tightened(policy).map(Some),
                );
        }
        policy.map_or(Ok(None), |policy| Self::new(policy, namespace))
    }

    pub(crate) fn check_limit(&self, kind: SandboxLimit, count: usize) -> Checked<()> {
        self.policy.limits.check(kind, count, Span::default())
    }

    pub(crate) fn check_value(&self, value: &UiValue) -> Checked<()> {
        let mut pending = smallvec::SmallVec::<[&UiValue; 8]>::from_slice(&[value]);
        while let Some(value) = pending.pop() {
            match value {
                UiValue::Str(text) => self.check_limit(SandboxLimit::StringBytes, text.len())?,
                UiValue::List(values) => {
                    self.check_limit(SandboxLimit::ForItems, values.len())?;
                    pending.extend(values.iter());
                }
                UiValue::Object(fields) => {
                    for (key, value) in fields.iter() {
                        self.check_limit(SandboxLimit::StringBytes, key.len())?;
                        pending.push(value);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn check_bundle_tag(&self, tags: &[CustomTagSpec], tag: &str) -> Checked<()> {
        let builtin = match tag {
            "stack" | "frame" | "flow" | "divider" | "hud_layer" | "scroll" => {
                Some(SandboxTags::BOX)
            }
            "TextInput" | "TextArea" | "rich" => Some(SandboxTags::TEXT),
            "image" => Some(SandboxTags::SPRITE),
            "canvas" | "render_slot" => Some(SandboxTags::NONE),
            _ => builtin_tag(tag).map(|spec| spec.sandbox_tag),
        };
        let custom = crate::schema::registered_tag(tags, tag).map(|spec| spec.sandbox_tag);
        if (builtin.is_some() || custom.is_some())
            && builtin
                .into_iter()
                .chain(custom)
                .all(|tag| self.policy.allowed_tags.contains(tag))
        {
            return Ok(());
        }
        Err(issue(
            ValidationKind::Tag,
            Span::default(),
            format!("tag `{tag}` is not allowed"),
        ))
    }

    pub(crate) fn bound_bundle_gpu(
        &self,
        mut demand: crate::patch::GpuAdmissionBudget,
        blur: f32,
        drag_preview: bool,
    ) -> Checked<crate::patch::GpuAdmissionBudget> {
        let span = Span::default();
        if demand.isolated_layers != 0 || demand.backdrop_blurs != 0 {
            let bounds = self
                .policy
                .gpu_surface
                .filter(|bounds| {
                    !bounds.attachment_extent.contains(&0)
                        && bounds.max_scale.is_finite()
                        && bounds.max_scale > 0.0
                })
                .ok_or_else(bundle_gpu_bounds)?;
            let radius = (f64::from(blur) * f64::from(bounds.max_scale)).ceil();
            if !radius.is_finite() || radius >= u64::MAX as f64 {
                return Err(bundle_gpu_bounds());
            }
            demand.blur_radius = radius as u64;
            let [width, height] = bounds.attachment_extent.map(u64::from);
            let attachments = 1 + demand.isolated_layers * 3 + demand.backdrop_blurs * 9;
            demand.offscreen_samples = (width * height)
                .checked_mul(u64::from(bounds.max_samples_per_pixel.get()))
                .and_then(|samples| samples.checked_mul(attachments))
                .ok_or_else(bundle_gpu_bounds)?;
        }
        if drag_preview {
            demand = demand.combine(demand, span)?;
        }
        demand.check(self.policy.limits.gpu, span)?;
        Ok(demand)
    }

    pub(crate) fn check_bundle_surface(
        &self,
        demand: crate::patch::GpuAdmissionBudget,
        tree: &UiTree,
        surface: Option<fret_core::NodeId>,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> Checked<()> {
        if demand.offscreen_samples == 0 {
            return Ok(());
        }
        let bounds = self.policy.gpu_surface.ok_or_else(bundle_gpu_bounds)?;
        let check = |size: [f32; 2], scale: f32| {
            (scale.is_finite()
                && scale > 0.0
                && scale <= bounds.max_scale
                && size
                    .into_iter()
                    .zip(bounds.attachment_extent)
                    .all(|(value, limit)| {
                        let physical = (f64::from(value) * f64::from(scale)).ceil();
                        physical.is_finite() && physical >= 0.0 && physical <= f64::from(limit)
                    }))
            .then_some(())
            .ok_or_else(bundle_gpu_bounds)
        };
        if let Some(environment) = environment {
            check(environment.viewport.size, environment.scale)?;
        }
        if let Some(mapping) =
            surface.and_then(|surface| tree.surface_mapping(tree.interaction_root(surface)))
        {
            let (width, height) = mapping.render_surface().logical_size();
            check([width, height], mapping.scale())?;
        }
        Ok(())
    }

    fn tightened(&self, policy: &SandboxPolicy) -> Checked<Self> {
        if policy.trusted {
            return Ok(self.clone());
        }
        let next = self.policy.intersect_policy(policy);
        Self::new(&next, Some(&self.namespace))?.ok_or_else(|| {
            issue(
                ValidationKind::Namespace,
                Span::default(),
                "expected an untrusted policy",
            )
        })
    }

    accessors! {
        pub(crate) fn new(policy: &SandboxPolicy, namespace: Option<&MountId>) -> Checked<Option<Self>> = {
            if policy.trusted { return Ok(None); }
            let namespace = namespace.filter(|id| {
                id.0.split_once('.').is_some_and(|(kind, name)| {
                    matches!(kind, "mod" | "ai") && namespace_segment(name)
                }) && policy.allowed_namespaces.contains(id)
            }).ok_or_else(|| issue(ValidationKind::Namespace, Span::default(), "mount namespace is not allowed"))?;
            Ok(Some(Self { policy: Arc::new(policy.clone()), namespace: namespace.clone() }))
        };
        pub(crate) fn access(&self, store: &DataStore, name: &str, origin: PathOrigin,
            write: bool, span: Span) -> Checked<()> =
            self.access_in(store, &self.namespace, name, origin, write, span);
        /// Checks a resolved path against its mount's private storage namespace.
        pub(crate) fn access_in(&self, store: &DataStore, namespace: &MountId, name: &str, origin: PathOrigin,
            write: bool, span: Span) -> Checked<()> = {
            use PathOrigin::*;
            let visible = store.find_path(name).is_none_or(|id| {
                store.origin(id) == Some(origin) && store.privacy(id) != Some(PathPrivacy::Secret)
            });
            let allowed = match origin {
                Host => !name.starts_with("mod.") && !name.starts_with("ai.")
                    && self.policy.readable_host_paths.matching(name, '.').is_some()
                    && (!write || self.policy.writable_host_paths.matching(name, '.').is_some()),
                Local => namespace.contains(name),
                Token => !write && (namespace.contains(name) || is_system_token(name)),
                Asset => !write && binding_uri(name).is_some_and(|uri| self.policy.check_asset(uri, span).is_ok()),
            };
            let kind = if write { ValidationKind::WritePath } else { ValidationKind::ReadPath };
            (visible && allowed).then_some(()).ok_or_else(|| issue(kind, span, format!("path `{name}` is not accessible")))
        };
        pub(crate) fn action(&self, name: &str, span: Span) -> Checked<SmolStr> = {
            let name = if namespace_segment(name) { self.namespace.qualify(name) } else { name.into() };
            let allowed = self.namespace.contains(&name) && name.split('.').all(namespace_segment)
                && self.policy.allowed_actions.matching(&name, '.').is_some();
            allowed.then_some(name).ok_or_else(|| issue(ValidationKind::Action, span, "action is not allowed"))
        };
        pub(crate) fn confirmation(&self, name: &str) -> Option<&str> = {
            self.policy.allowed_actions.matching(name, '.')?;
            self.namespace.contains(name).then_some(())?;
            self.policy.action_prompts.matching(name, '.').map(SmolStr::as_str)
        };
        pub(crate) fn validate_source(&self, source: &UiBlueprint, custom_tags: &[CustomTagSpec],
            entry_template: Option<&str>, resolved: Option<&dyn Fn(&Node) -> bool>) -> Checked<()> = {
            let policy = &self.policy;
            let computed = source.declarations("computed").count();
            policy.limits.check(SandboxLimit::Computed, computed, Span::default())?;
            let reachable = entry_template.and_then(|entry| reachable_template_indices(source, entry));
            let mut scan = Scan {
                limits: policy.limits, tags: policy.allowed_tags, custom_tags, resolved,
                nodes: 0, metadata_nodes: 0, bindings: 0, styles: 0, keyframes: 0, attribute_owners: 0,
            };
            for (index, node) in source.declarations.iter().enumerate() {
                if node.tag == "template"
                    && node.span.file_id != 0
                    && reachable
                        .as_ref()
                        .is_some_and(|set| !set.contains(&index))
                {
                    continue;
                }
                scan.node(node, 1, ScanScope::File)?;
            }
            Ok(())
        };
        pub(crate) fn validate_module(&self, module: &CompiledModule, store: &DataStore, template: &str) -> Checked<()> = {
            let source = module.documents();
            #[cfg(feature = "source")]
            if let Some(bundle) = module.bundle() {
                let Some(bus) = bundle.host_bus() else {
                    return Err(issue(
                        ValidationKind::ReadPath,
                        Span::default(),
                        "compiled bundle is missing host bus bindings",
                    ));
                };
                let extern_decls: std::collections::BTreeMap<u64, (&str, Span)> = source
                    .declarations("extern")
                    .filter_map(|node| {
                        let name = node.name().ok()?;
                        Some((fret_loader::blake3_64(name.as_bytes()), (name, node.span)))
                    })
                    .collect();
                for index in 0..bus.header.extern_count as usize {
                    let Some(desc) = bus.extern_slot(index) else {
                        return Err(issue(
                            ValidationKind::ReadPath,
                            Span::default(),
                            "invalid compiled extern descriptor",
                        ));
                    };
                    let Some(&(name, span)) = extern_decls.get(&desc.key_hash) else {
                        return Err(issue(
                            ValidationKind::ReadPath,
                            Span::default(),
                            "compiled bundle extern is missing from source declarations",
                        ));
                    };
                    let writable = desc.flags & fret_loader::EXTERN_FLAG_READONLY == 0;
                    self.access(store, name, PathOrigin::Host, writable, span)?;
                }
                let action_decls: std::collections::BTreeMap<u64, (&str, Span)> = source
                    .declarations("action")
                    .filter_map(|node| {
                        let name = node.name().ok()?;
                        Some((fret_loader::blake3_64(name.as_bytes()), (name, node.span)))
                    })
                    .collect();
                for index in 0..bus.header.action_count as usize {
                    let Some(desc) = bus.action(index) else {
                        return Err(issue(
                            ValidationKind::Action,
                            Span::default(),
                            "invalid compiled action descriptor",
                        ));
                    };
                    let Some(&(name, span)) = action_decls.get(&desc.key_hash) else {
                        return Err(issue(
                            ValidationKind::Action,
                            Span::default(),
                            "compiled bundle action is missing from source declarations",
                        ));
                    };
                    self.action(name, span)?;
                }
                return Ok(());
            }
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

pub(crate) fn bundle_gpu_bounds() -> ValidationIssue {
    issue(
        ValidationKind::GpuBoundsUnproved,
        Span::default(),
        "bundle GPU effects require finite radius, surface extent, scale, and sample bounds",
    )
}

pub(crate) fn intersect_parse_limits(left: ParseLimits, right: ParseLimits) -> ParseLimits {
    ParseLimits {
        max_bytes: left.max_bytes.min(right.max_bytes),
        max_depth: left.max_depth.min(right.max_depth),
        max_errors: left.max_errors.min(right.max_errors),
    }
}
#[derive(Clone, Copy)]
enum ScanScope {
    File,
    Theme,
    Layer,
    Timeline,
    Template,
    /// Non-UI metadata declarations (`tokens`, `style` properties, `at` keyframe properties, `import`).
    /// Still enforces `Depth`, `StringBytes`, `Bindings`, `StyleRules`, `Keyframes`, and `material`/`Texture` guards.
    Metadata,
    Other,
}

fn reachable_template_indices(source: &UiBlueprint, entry: &str) -> Option<FxHashSet<usize>> {
    let mut by_span = FxHashMap::default();
    let mut by_qualified = FxHashMap::default();
    let mut by_raw_name: FxHashMap<SmolStr, Vec<usize>> = FxHashMap::default();
    for (index, node) in source.declarations.iter().enumerate() {
        if node.tag != "template" {
            continue;
        }
        by_span.insert(node.span, index);
        if let Ok(qualified) = source.qualified(node) {
            by_qualified.insert(SmolStr::from(qualified.as_ref()), index);
        }
        if let Ok(name) = node.name() {
            by_raw_name
                .entry(SmolStr::from(name))
                .or_default()
                .push(index);
        }
    }
    let mut visible_cache: FxHashMap<u32, FxHashMap<SmolStr, Span>> = FxHashMap::default();
    let mut resolve_visible = |file_id: u32, spelling: &str| -> Option<usize> {
        let map = visible_cache.entry(file_id).or_insert_with(|| {
            source
                .visible_bindings(file_id)
                .into_iter()
                .filter(|binding| binding.kind == SymbolKind::Template)
                .map(|binding| (SmolStr::from(binding.spelling), binding.declaration))
                .collect()
        });
        map.get(spelling)
            .and_then(|span| by_span.get(span).copied())
    };

    let mut queue = Vec::new();
    let mut reachable = FxHashSet::default();
    let enqueue = |index: usize, queue: &mut Vec<usize>, reachable: &mut FxHashSet<usize>| {
        if reachable.insert(index) {
            queue.push(index);
        }
    };

    if let Some(index) = resolve_visible(0, entry) {
        enqueue(index, &mut queue, &mut reachable);
    }
    if let Some(&index) = by_qualified.get(entry) {
        enqueue(index, &mut queue, &mut reachable);
    }
    for (index, node) in source.declarations.iter().enumerate() {
        if node.tag == "template" && node.span.file_id == 0 && node.name().ok() == Some(entry) {
            enqueue(index, &mut queue, &mut reachable);
        }
    }
    if queue.is_empty() {
        return None;
    }

    while let Some(index) = queue.pop() {
        let mut stack: Vec<&Node> = source.declarations[index].children.iter().collect();
        while let Some(node) = stack.pop() {
            let tag = node.tag.as_str();
            if matches!(
                tag,
                "tokens"
                    | "style"
                    | "on"
                    | "state"
                    | "param"
                    | "computed"
                    | "out"
                    | "let"
                    | "event"
                    | "@root"
                    | "@choreography"
                    | "@style-let"
                    | "provide"
                    | "consume"
            ) {
                continue;
            }
            if tag == "use" {
                if let Ok(target) = node.name() {
                    let base = target.split("::<").next().unwrap_or(target);
                    if let Some(callee) = resolve_visible(node.span.file_id, base) {
                        enqueue(callee, &mut queue, &mut reachable);
                    }
                    if let Some(indices) = by_raw_name.get(target) {
                        for &callee in indices {
                            enqueue(callee, &mut queue, &mut reachable);
                        }
                    }
                }
            } else if !is_flow(tag) && tag != "match-arm" {
                let base = tag.split("::<").next().unwrap_or(tag);
                if let Some(callee) = resolve_visible(node.span.file_id, base) {
                    enqueue(callee, &mut queue, &mut reachable);
                }
                if let Some(indices) = by_raw_name.get(tag) {
                    for &callee in indices {
                        if source.declarations[callee].span.file_id == node.span.file_id
                            || tag.starts_with("$spec$")
                            || source.module_scope(node.span.file_id).is_none()
                        {
                            enqueue(callee, &mut queue, &mut reachable);
                        }
                    }
                }
            }
            stack.extend(node.children.iter());
        }
    }
    Some(reachable)
}

fn is_zero_ui_node_declaration(scope: ScanScope, tag: &str) -> bool {
    use ScanScope::*;
    matches!(
        (scope, tag),
        (Metadata, _)
            | (
                File,
                "theme" | "layer" | "keyframes" | "tokens" | "style" | "import"
            )
            | (Theme, "layer" | "tokens" | "style" | "import")
            | (Layer, "tokens" | "style")
            | (Timeline, "at")
            | (Template, "tokens" | "style")
    )
}

struct Scan<'a> {
    limits: SandboxLimits,
    tags: SandboxTags,
    custom_tags: &'a [CustomTagSpec],
    resolved: Option<&'a dyn Fn(&Node) -> bool>,
    nodes: usize,
    metadata_nodes: usize,
    bindings: usize,
    styles: usize,
    keyframes: usize,
    attribute_owners: usize,
}

impl Scan<'_> {
    fn nodes(&mut self, nodes: &[Node], depth: usize, scope: ScanScope) -> Checked<()> {
        for node in nodes {
            self.node(node, depth, scope)?;
        }
        Ok(())
    }

    fn node(&mut self, node: &Node, depth: usize, scope: ScanScope) -> Checked<()> {
        let span = node.span;
        let zero_ui = is_zero_ui_node_declaration(scope, node.tag.as_str());
        if zero_ui {
            self.metadata_nodes = self.metadata_nodes.saturating_add(1 + node.entries.len());
            let metadata_limit = self.limits.max_nodes.saturating_mul(8).max(32_768);
            if self.metadata_nodes > metadata_limit {
                return Err(SandboxLimit::Nodes.issue(metadata_limit, span));
            }
            self.limits.check(SandboxLimit::Depth, depth, span)?;
        } else {
            self.visit(1 + node.entries.len(), depth, span)?;
        }
        self.string(&node.tag, span)?;
        if node
            .entries
            .iter()
            .any(|entry| entry.field().starts_with("@fact:"))
        {
            self.attribute_owners += 1;
            self.limits
                .check(SandboxLimit::AttributeOwners, self.attribute_owners, span)?;
        }
        let children = self.declaration(node, scope)?;
        for entry in node.entries.iter() {
            self.entry(entry, depth)?;
        }
        self.nodes(&node.children, depth + 1, children)
    }

    fn declaration(&mut self, node: &Node, scope: ScanScope) -> Checked<ScanScope> {
        use ScanScope::*;
        let tag = node.tag.as_str();
        let span = node.span;
        Ok(match (scope, tag) {
            (File, "theme") => Theme,
            (File | Theme, "layer") => Layer,
            (File, "keyframes") => Timeline,
            (File, "template") => Template,
            (File | Theme | Layer | Template | Metadata, "tokens") | (File | Theme, "import") => {
                Metadata
            }
            (File | Theme | Layer | Template | Metadata, "style") => {
                self.styles += 1;
                self.limits
                    .check(SandboxLimit::StyleRules, self.styles, span)?;
                if node
                    .children
                    .iter()
                    .any(|prop| canonical_property("", &prop.tag) == "material")
                {
                    self.tags.require_material(span)?;
                }
                Metadata
            }
            (Timeline, "at") => {
                self.keyframes += 1;
                self.limits
                    .check(SandboxLimit::Keyframes, self.keyframes, span)?;
                Metadata
            }
            (Metadata, _) => Metadata,
            (
                Template,
                "on" | "state" | "param" | "computed" | "out" | "let" | "event" | "@root"
                | "@choreography",
            ) => Other,
            (Template, "match-arm") => Template,
            (Template, tag) => {
                if !is_flow(tag) {
                    if self.resolved.is_some_and(|resolved| !resolved(node)) {
                        self.require_tag(tag, span)?;
                    }
                    if node
                        .entries
                        .iter()
                        .any(|entry| canonical_property(tag, entry.field()) == "material")
                    {
                        self.tags.require_material(span)?;
                    }
                }
                Template
            }
            _ => Other,
        })
    }

    fn require_tag(&self, tag: &str, span: Span) -> Checked<()> {
        let builtin = builtin_tag(tag);
        let custom = self.custom_tags.iter().find(|spec| spec.tag == tag);
        if (builtin.is_some() || custom.is_some())
            && builtin
                .into_iter()
                .chain(custom)
                .all(|spec| self.tags.contains(spec.sandbox_tag))
        {
            Ok(())
        } else {
            Err(issue(
                ValidationKind::Tag,
                span,
                format!("tag `{tag}` is not allowed"),
            ))
        }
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
                PropExpr::WriteTarget(text) | PropExpr::Expression(text) | PropExpr::Token(text) => {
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
            self.mount_with_tags(tree, store, template, options, policy, &[]);
        /// Validates and mounts this draft with the host's registered extension tags.
        pub fn mount_with_tags(&self, tree: &mut UiTree, store: &mut DataStore, template: &str, options: MountOptions,
            policy: &SandboxPolicy, custom_tags: &[CustomTagSpec]) -> Result<MountedBlueprint, Vec<ValidationIssue>> =
            Sandbox::new(policy, options.namespace.as_ref()).and_then(|sandbox| {
                mount_internal(tree, store, self.source.clone(), template, options, custom_tags, sandbox)
            }).map_err(|issue| vec![issue]);
        /// Validates and mounts this draft under an explicit [`MountProfile`].
        pub fn mount_with_profile(&self, tree: &mut UiTree, store: &mut DataStore, template: &str, options: MountOptions,
            profile: &MountProfile, custom_tags: &[CustomTagSpec]) -> Result<MountedBlueprint, Vec<ValidationIssue>> = {
            let policy = profile.to_sandbox_policy();
            self.mount_with_tags(tree, store, template, options, &policy, custom_tags)
        };
        /// Applies a transactional patch batch under an explicit [`MountProfile`].
        /// A sandboxed mount never weakens back to [`MountProfile::Trusted`].
        pub fn apply_with_profile(&mut self, tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
            profile: &MountProfile, ops: impl IntoIterator<Item = PatchOp>) -> Result<(), Vec<ValidationIssue>> = {
            let policy = profile.to_sandbox_policy();
            self.apply(tree, store, mounted, &policy, ops)
        };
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
                if ops.peek().is_none() {
                    if sandbox.as_ref() != mounted.sandbox() {
                        patch_draft(tree, store, mounted, self.source.clone(), sandbox, &FxHashSet::default())?;
                    }
                    return Ok(());
                }
                let mut candidate = self.source.as_ref().clone();
                let mut writes = FxHashSet::default();
                let parse_limits = sandbox.as_ref().map_or_else(
                    || policy.parse_limits,
                    |sandbox| sandbox.policy.parse_limits(),
                );
                for (index, op) in ops {
                    if let Some(sandbox) = &sandbox {
                        sandbox.policy.limits.check(SandboxLimit::PatchOpsPerBatch, index + 1, Span::default())?;
                    }
                    edit(&mut candidate, op, &mut writes, parse_limits)?;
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

fn edit(
    source: &mut UiBlueprint,
    op: PatchOp,
    writes: &mut FxHashSet<SmolStr>,
    _parse_limits: ParseLimits,
) -> Checked<()> {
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
        PatchOp::UpsertStyle { style } => {
            return Err(invalid(
                style.span,
                "Style edits require recompiling the source document",
            )
            .into());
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
    fn find(source: &UiBlueprint, target: &NodeAddress) -> Checked<Vec<usize>> = {
        let mut found: Option<Vec<usize>> = None;
        let mut path: Vec<usize> = Vec::new();
        let mut stack: Vec<(&[Node], usize)> = vec![(&source.declarations, 0)];
        while let Some((nodes, next_index)) = stack.last_mut() {
            if *next_index >= nodes.len() {
                stack.pop();
                path.pop();
                continue;
            }
            let index = *next_index;
            *next_index += 1;
            let node = &nodes[index];
            let declaration = stack.len() == 1;
            path.push(index);
            let matches = match target {
                NodeAddress::Template(name) => {
                    declaration
                        && node.tag == "template"
                        && source.qualified(node)?.as_ref() == name.as_str()
                }
                NodeAddress::Key(name) => !declaration && node.tag != "for" && node.text("key") == Some(name),
                NodeAddress::Anchor { file_id, name } => node.span.file_id == *file_id && node.text("@anchor") == Some(name),
                NodeAddress::SourceSpan(span) => !declaration && *span == node.span,
            };
            if matches && found.replace(path.clone()).is_some() {
                return Err(issue(ValidationKind::Address, node.span, "ambiguous node address"));
            }
            if (!declaration || node.tag == "template") && !node.children.is_empty() {
                stack.push((&node.children, 0));
            } else {
                path.pop();
            }
        }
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
