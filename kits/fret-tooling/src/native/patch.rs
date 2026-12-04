//! Protocol 2 plans against physical CST sites, not retained instances.

mod address;
mod plan;

use std::collections::BTreeMap;

use fret_data::schema::{BindingMode, DescriptorCatalog};
use fret_syntax::SyntaxKind;
use serde::{Deserialize, Serialize};

use crate::{Source, TextEdit, sha256};

use super::catalog::TagScope;

pub use plan::{patch_declaration_digest, plan_native_patch};

macro_rules! roles {
    ($($role:ident),+ $(,)?) => {
        /// Physical syntactic role of a patch target.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum PatchRole { $($role),+ }

        impl PatchRole {
            fn syntax(self) -> SyntaxKind {
                match self { $(Self::$role => SyntaxKind::$role),+ }
            }

            fn supports(kind: SyntaxKind) -> bool {
                matches!(kind, $(SyntaxKind::$role)|+)
            }
        }
    };
}

roles!(
    Module,
    Import,
    Template,
    Param,
    State,
    Computed,
    Extern,
    Action,
    Node,
    Actual,
    Property,
    Theme,
    LayerBlock,
    SharedStyle,
    InlineStyle,
    Recipe,
    RecipeCase,
    Keyframes,
    Frame,
    Slot,
    IfNode,
    ForNode,
    MatchNode,
    NodeArm,
    On,
    Handler,
    EmitOp,
    SetOp,
    Provide,
    Consume,
    Keymap,
    Pack,
    PackSpread,
    CommandContext,
    ContextEntry,
    DirectiveAttachment,
    StandaloneBlock,
    StandaloneLeaf,
);

/// An explicitly qualified style address. `None` denotes module scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleAddress {
    pub theme: Option<String>,
    pub layer: String,
    pub rule_anchor: String,
}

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
pub struct NativePatchContext {
    pub ordered_projections: Vec<PatchProjection>,
    pub ordered_imports: Vec<PatchImport>,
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
pub struct NativePatchSnapshot {
    pub entry: String,
    pub sources: BTreeMap<String, Source>,
    pub context: NativePatchContext,
    pub catalog: DescriptorCatalog,
    pub tag_scopes: BTreeMap<String, TagScope>,
}

impl NativePatchSnapshot {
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
            .map(|(uri, scope)| (uri, &scope.package, &scope.aliases, &scope.imports))
            .collect();
        let pinned = (&self.entry, revisions, &self.context, descriptors, scopes);
        sha256(&serde_json::to_vec(&pinned).expect("snapshot metadata is JSON serializable"))
    }
}

/// Physical document and named declaration (`$module` for the module itself).
/// Use a lexical handle/anchor chain, a style address, or a node-only CST path
/// from the root. Paths are valid only under the batch's exact baseline.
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
    pub style: Option<StyleAddress>,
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
    Bare { property: String },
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
pub enum NativePatchOp {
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
pub struct NativePatchBatch {
    pub protocol: u32,
    pub baseline: String,
    pub ops: Vec<NativePatchOp>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NativePatchError {
    #[error("patch baseline or projection is stale")]
    Stale,
    #[error("ambiguous physical target or slot: {0}")]
    Ambiguous(String),
    #[error("patch conflict: {0}")]
    Conflict(String),
}

/// Drafts and edits are returned together. Syntax-only previews have no approval.
#[derive(Debug, Clone)]
pub struct NativePatchPlan {
    pub baseline: String,
    pub approval: Option<String>,
    pub edits: BTreeMap<String, Vec<TextEdit>>,
    pub drafts: BTreeMap<String, Source>,
}

/// Compiler hook called once with the complete, strictly parsed candidate snapshot.
pub type NativeSemanticValidator<'a> =
    dyn FnMut(&BTreeMap<String, String>) -> Result<(), String> + 'a;

/// Compiles a complete candidate snapshot through `fret-data`'s Native loader and compiler.
pub fn validate_native_patch_compile(
    snapshot: &NativePatchSnapshot,
    candidate: &BTreeMap<String, String>,
    custom_tags: &[fret_data::patch::CustomTagSpec],
) -> Result<(), String> {
    use fret_data::asset::{
        AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_native_blueprint,
    };

    let mut roots = PackageRoots::new();
    for package in snapshot.context.package_uris.keys() {
        let _ = roots.insert(package);
    }
    for uri in std::iter::once(snapshot.entry.as_str()).chain(candidate.keys().map(String::as_str))
    {
        if let Some(package) = uri
            .strip_prefix('@')
            .and_then(|rest| rest.split_once('/'))
            .and_then(|(scope, tail)| {
                let name = tail.split('/').next()?;
                (!scope.is_empty() && !name.is_empty()).then(|| format!("@{scope}/{name}"))
            })
        {
            let _ = roots.insert(&package);
        }
    }
    let entry = roots
        .resolve(&snapshot.entry)
        .map_err(|error| error.to_string())?;
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, text) in candidate {
        provider
            .insert(
                uri,
                AssetBytes::Shared(std::sync::Arc::from(text.as_bytes())),
            )
            .map_err(|error| error.to_string())?;
    }
    match load_native_blueprint(&mut provider, &entry).map_err(|error| error.to_string())? {
        LoadOutcome::Ready(blueprint) => blueprint
            .compile(custom_tags)
            .map(|_| ())
            .map_err(|error| error.to_string()),
        LoadOutcome::Pending { uris, .. } => {
            Err(format!("candidate has unresolved imports: {uris:?}"))
        }
    }
}

/// Plans a Native patch batch and approves it through `fret-data`'s real Native compiler.
pub fn plan_native_patch_checked(
    snapshot: &NativePatchSnapshot,
    batch: &NativePatchBatch,
    custom_tags: &[fret_data::patch::CustomTagSpec],
) -> Result<NativePatchPlan, NativePatchError> {
    let mut validate = |candidate: &BTreeMap<String, String>| {
        validate_native_patch_compile(snapshot, candidate, custom_tags)
    };
    plan_native_patch(snapshot, batch, Some(&mut validate))
}
