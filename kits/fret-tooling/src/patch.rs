//! Revision-pinned source patches over physical CST sites.

mod address;
mod impact;
mod plan;

use std::collections::BTreeMap;

use fret_data::schema::{BindingMode, DescriptorCatalog};
use serde::{Deserialize, Serialize};

use crate::{Source, TextEdit, sha256};

use super::catalog::TagScope;

pub use impact::{
    AbiChange, Change, PatchImpactReport, PatchPreview, PresentationChange, PrivacyChange,
    ReloadDecision, ReloadEvidence, ReloadResetReason, ReloadResources, ReloadSurvivor,
    preview_patch_impact, preview_patch_impact_with,
};
pub use plan::{patch_approval, patch_declaration_digest, plan_patch};

use fret_syntax::{SyntaxKind as K, SyntaxNode};

macro_rules! roles {
    ($($role:ident => $kind:ident),+ $(,)?) => {
        /// Physical syntactic role of a patch target.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum PatchRole { $($role),+ }

        impl PatchRole {
            fn matches(self, node: &SyntaxNode) -> bool {
                match self {
                    Self::RichTextInlineList => plan::is_rich_text_inline_list(node),
                    Self::RichTextInline => plan::is_rich_text_inline(node),
                    _ => node.kind() == match self { $(Self::$role => K::$kind),+ },
                }
            }

            fn supports(kind: K) -> bool {
                [$(K::$kind),+].contains(&kind)
            }
        }
    };
}

roles!(
    Module => Module,
    Import => Import,
    Reexport => Reexport,
    Component => Component,
    CompParams => CompParams,
    ComponentBody => ComponentBody,
    Param => Param,
    SkinParam => SkinParam,
    State => State,
    Computed => Computed,
    Extern => Extern,
    Action => Action,
    Node => Node,
    NodeBody => NodeBody,
    Actuals => Actuals,
    Actual => Actual,
    RootSpread => RootSpread,
    Property => Property,
    Tokens => Tokens,
    TokenField => TokenField,
    TokenGroup => TokenGroup,
    Theme => Theme,
    ThemeField => ThemeField,
    ThemeGroup => ThemeGroup,
    Skin => Skin,
    SkinBody => SkinBody,
    SkinLeafBody => SkinLeafBody,
    SkinSpread => SkinSpread,
    PartSkin => PartSkin,
    WhenBlock => WhenBlock,
    ModOverride => ModOverride,
    ModBody => ModBody,
    ModPart => ModPart,
    ModPartBody => ModPartBody,
    Keyframes => Keyframes,
    Frame => Frame,
    Slot => Slot,
    Body => Body,
    ElseNode => ElseNode,
    FillSlot => FillSlot,
    IfNode => IfNode,
    ForNode => ForNode,
    MatchNode => MatchNode,
    NodeArm => NodeArm,
    On => On,
    Handler => Handler,
    EmitOp => EmitOp,
    SetOp => SetOp,
    Provide => Provide,
    Consume => Consume,
    Keymap => Keymap,
    CommandContext => CommandContext,
    ContextEntry => ContextEntry,
    DirectiveAttachment => DirectiveAttachment,
    Directive => Directive,
    DeclSuffix => DeclSuffix,
    EnumDecl => Enum,
    RecordDecl => Struct,
    Choreography => Choreo,
    TransitionEdge => Edge,
    RichTextInline => RecordField,
    RichTextInlineList => RecordExpr,
    RecordField => RecordField,
    PartSpec => PartSpec,
    ExportPart => ExportPart,
    OverridePart => OverridePart,
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchEditScope {
    Definition,
    CallSite,
}

/// A host-verified physical endpoint of a projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchPhysicalSite {
    pub document: String,
    pub owner: String,
    pub path: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchProjection {
    pub id: String,
    pub definition: PatchPhysicalSite,
    pub call_site: PatchPhysicalSite,
}

/// Resolved host inputs that must remain unchanged between planning and approval.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchContext {
    pub ordered_projections: Vec<PatchProjection>,
    pub ordered_imports: Vec<PatchImport>,
    /// Physical backing identity by document URI, pinned for transaction approval.
    pub package_uris: BTreeMap<String, String>,
    pub descriptor_digest: String,
    pub profile_digest: String,
    pub catalog_digest: String,
    pub reflection_digest: String,
    pub lock_digests: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchImport {
    pub from: String,
    pub document: String,
    pub package: String,
    pub alias: Option<String>,
}

/// Immutable for the duration of planning; callers supply all physical read sources.
#[derive(Debug, Clone, Default)]
pub struct PatchSnapshot {
    pub entry: String,
    pub sources: BTreeMap<String, Source>,
    pub context: PatchContext,
    pub catalog: DescriptorCatalog,
    pub tag_scopes: BTreeMap<String, TagScope>,
}

impl PatchSnapshot {
    pub fn baseline(&self) -> String {
        let revisions: Vec<_> = self
            .sources
            .iter()
            .map(|(uri, doc)| (uri, doc.version()))
            .collect();
        let descriptors: Vec<_> = self
            .catalog
            .iter()
            .map(|descriptor| descriptor.digest())
            .collect();
        let scopes: Vec<_> = self
            .tag_scopes
            .iter()
            .map(|(uri, scope)| {
                (
                    uri,
                    &scope.package,
                    &scope.aliases,
                    &scope.imports,
                    &scope.import_packages,
                )
            })
            .collect();
        let pinned = (&self.entry, revisions, &self.context, descriptors, scopes);
        sha256(&serde_json::to_vec(&pinned).expect("snapshot metadata is JSON serializable"))
    }
}

/// Physical document and named declaration (`$module` for the module itself).
/// Use a lexical handle chain or a node-only CST path from the root. Paths are valid only under the batch's exact baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchTarget {
    pub document: String,
    pub owner: String,
    pub kind: PatchRole,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub site: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<usize>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_scope: Option<PatchEditScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_handle: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchPresence {
    Present,
    Absent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchExpect {
    pub presence: PatchPresence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declaration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<BindingMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PatchPropertySlot {
    /// A property in a skin, `when`, part or frame. Dot segments address record fields.
    Bare { property: String },
    /// A named node argument. Dot segments address record fields within its value.
    Actual { property: String },
}

/// The exact old role and SHA-256 of the CST node's physical bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchNodeExpect {
    pub kind: PatchRole,
    pub digest: String,
}

/// `previous: null` requires insertion before the first sibling in this list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchBefore {
    pub parent: PatchTarget,
    pub anchor: PatchTarget,
    pub previous: Option<PatchTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchNeighbors {
    pub parent: PatchTarget,
    pub previous: Option<PatchTarget>,
    pub next: Option<PatchTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
pub enum PatchOp {
    SetProperty {
        target: PatchTarget,
        slot: PatchPropertySlot,
        expect: PatchExpect,
        replacement: String,
    },
    UpdateState {
        target: PatchTarget,
        name: String,
        expect: PatchExpect,
        replacement: String,
    },
    UpdateDefault {
        target: PatchTarget,
        name: String,
        expect: PatchExpect,
        replacement: String,
    },
    UpdateComputed {
        target: PatchTarget,
        name: String,
        expect: PatchExpect,
        replacement: String,
    },
    AddEndpoint {
        target: PatchTarget,
        endpoint: String,
        expect: PatchExpect,
        replacement: String,
    },
    InsertBefore {
        expect: Box<PatchBefore>,
        replacement: String,
        handle: Option<String>,
    },
    Move {
        target: PatchTarget,
        expect: Box<PatchNeighbors>,
        destination: Box<PatchBefore>,
    },
    Remove {
        target: PatchTarget,
        expect: PatchNodeExpect,
    },
    Replace {
        target: PatchTarget,
        expect: PatchNodeExpect,
        replacement: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchBatch {
    pub protocol: u32,
    pub baseline: String,
    pub ops: Vec<PatchOp>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PatchError {
    #[error("patch baseline or projection is stale")]
    Stale,
    #[error("ambiguous physical target or slot: {0}")]
    Ambiguous(String),
    #[error("patch conflict: {0}")]
    Conflict(String),
}

/// Drafts and edits are returned together. Syntax-only previews have no approval.
#[derive(Debug, Clone)]
pub struct PatchPlan {
    pub baseline: String,
    pub approval: Option<String>,
    pub edits: BTreeMap<String, Vec<TextEdit>>,
    pub drafts: BTreeMap<String, Source>,
}

/// Compiles the candidate and returns a digest of all inputs read during verification.
/// The digest includes newly resolved imports as well as the original sources.
pub type SemanticValidator<'a> =
    dyn FnMut(&BTreeMap<String, String>) -> Result<String, String> + 'a;

/// Compiles a complete candidate snapshot through `fret-data`'s Fret loader and compiler.
pub fn validate_patch_compile(
    snapshot: &PatchSnapshot,
    candidate: &BTreeMap<String, String>,
    custom_tags: &[fret_data::patch::CustomTagSpec],
) -> Result<String, String> {
    let blueprint = load_candidate(
        snapshot,
        candidate
            .iter()
            .map(|(uri, text)| (uri.as_str(), text.as_str())),
        None,
    )?;
    let compiled = blueprint
        .compile(custom_tags)
        .map_err(|error| error.to_string())?;
    let sources = compiled.documents();
    let reads = sources
        .dependencies
        .iter()
        .map(|dependency| {
            let bytes = sources
                .source_snapshot(dependency.file_id)
                .ok_or("missing verified source")?
                .bytes();
            Ok((dependency.uri.as_str(), sha256(bytes)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(sha256(
        &serde_json::to_vec(&reads).expect("verified sources are JSON serializable"),
    ))
}

fn load_candidate<'a>(
    snapshot: &PatchSnapshot,
    sources: impl IntoIterator<Item = (&'a str, &'a str)>,
    policy: Option<&fret_data::SandboxPolicy>,
) -> Result<fret_data::UiBlueprint, String> {
    use fret_data::asset::{
        AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
        load_blueprint_with_policy,
    };

    let sources: Vec<_> = sources.into_iter().collect();
    let uris = std::iter::once(snapshot.entry.as_str()).chain(sources.iter().map(|(uri, _)| *uri));
    let declared_package = |uri: &str| {
        let package = snapshot.tag_scopes.get(uri)?.package.as_str();
        (package.starts_with('@')
            && uri
                .strip_prefix(package)
                .is_some_and(|path| path.starts_with('/')))
        .then_some(package)
    };
    let mut roots = PackageRoots::new();
    for package in uris.clone().filter_map(declared_package) {
        roots.insert(package).map_err(|error| error.to_string())?;
    }
    for uri in uris {
        // Self-contained snapshots can omit tag scopes. A scoped package URI
        // still has a file path after both package segments.
        if declared_package(uri).is_none()
            && uri.starts_with('@')
            && let Some((scope, tail)) = uri.split_once('/')
            && let Some((package, _)) = tail.split_once('/')
            && !roots.iter().any(|root| root == scope)
        {
            roots
                .insert(&format!("{scope}/{package}"))
                .map_err(|error| error.to_string())?;
        }
    }
    let entry = roots
        .resolve(&snapshot.entry)
        .map_err(|error| error.to_string())?;
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, text) in sources {
        provider
            .insert(
                uri,
                AssetBytes::Shared(std::sync::Arc::from(text.as_bytes())),
            )
            .map_err(|error| error.to_string())?;
    }
    let loaded = match policy {
        Some(policy) => load_blueprint_with_policy(&mut provider, &entry, policy),
        None => load_blueprint(&mut provider, &entry),
    };
    match loaded.map_err(|error| error.to_string())? {
        LoadOutcome::Ready(blueprint) => Ok(blueprint),
        LoadOutcome::Pending { uris, .. } => {
            Err(format!("candidate has unresolved imports: {uris:?}"))
        }
    }
}

/// Plans a Fret patch batch and approves it through `fret-data`'s real Fret compiler.
pub fn plan_patch_checked(
    snapshot: &PatchSnapshot,
    batch: &PatchBatch,
    custom_tags: &[fret_data::patch::CustomTagSpec],
) -> Result<PatchPlan, PatchError> {
    let mut validate = |candidate: &BTreeMap<String, String>| {
        validate_patch_compile(snapshot, candidate, custom_tags)
    };
    plan_patch(snapshot, batch, Some(&mut validate))
}
