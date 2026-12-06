//! Shared entry points for libFuzzer and deterministic corpus tests.

use fret_core::{UiTree, observe::SnapshotMode};
use fret_data::{
    BlueprintDraft, BlueprintError, DataStore, MountId, PatchOp, PathInterner, SandboxPolicy,
    UiBlueprint, ValidationIssue,
    asset::{AssetUri, InvalidAssetUri},
    expr::{CompiledExpr, ExprError},
    parse_blueprint,
};
use fret_test::stateful::{Observations, UiOp, decode_ops, run_ops};

pub const MAX_INPUT_BYTES: usize = 4096;

fn bounded_text(input: &[u8]) -> Option<&str> {
    if input.len() > MAX_INPUT_BYTES {
        return None;
    }
    std::str::from_utf8(input).ok()
}

pub fn blueprint(input: &[u8]) -> Option<Result<UiBlueprint, BlueprintError>> {
    Some(parse_blueprint(bounded_text(input)?))
}

pub fn expression(input: &[u8]) -> Option<Result<CompiledExpr, ExprError>> {
    let source = bounded_text(input)?;
    let mut paths = PathInterner::default();
    Some(CompiledExpr::compile_expr(source, |path| {
        paths.intern(path)
    }))
}

pub fn asset_uri(input: &[u8]) -> Option<Result<AssetUri, InvalidAssetUri>> {
    let parsed = AssetUri::new(bounded_text(input)?);
    if let Ok(uri) = &parsed {
        assert_eq!(AssetUri::new(uri.as_str()).as_ref(), Ok(uri));
    }
    Some(parsed)
}

pub fn patch_batch(input: &[u8]) -> Option<Result<(), Vec<ValidationIssue>>> {
    let ops: Vec<PatchOp> = serde_json::from_str(bounded_text(input)?).ok()?;
    let document = parse_blueprint(
        r#"@fret(1)

state count: Int = 1
computed total: Value = count
template Main {
    text &status {
        value: total
    }
}
"#,
    )
    .expect("the sandbox fixture must parse");
    let mut draft = BlueprintDraft::new(document);
    let namespace = MountId("mod.sample".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_patch_ops_per_batch = 2;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .expect("the sandbox fixture must mount");

    let source_before = draft.clone();
    let tree_before = tree.snapshot(SnapshotMode::Public);
    let store_before = store.snapshot();
    let result = draft.apply(&mut tree, &mut store, &mut mounted, &policy, ops);
    if result.is_err() {
        assert_eq!(draft.source(), source_before.source());
        assert_eq!(
            BlueprintDraft::from_mounted(&mounted).source(),
            source_before.source(),
        );
        assert_eq!(tree.snapshot(SnapshotMode::Public), tree_before);
        assert_eq!(store.snapshot(), store_before);
    }
    Some(result)
}

/// Replays a bounded operation stream, including its edit teardown, and returns the
/// decoded operations and the transitions validated by the stateful oracles.
#[must_use]
pub fn stateful_ui(input: &[u8]) -> (Vec<UiOp>, Observations) {
    let operations = decode_ops(&input[..input.len().min(MAX_INPUT_BYTES)]);
    let observed = if operations.is_empty() {
        Observations::default()
    } else {
        run_ops(&operations)
    };
    (operations, observed)
}
