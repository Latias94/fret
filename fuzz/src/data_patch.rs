//! Generative reactive `DataStore` + `BlueprintDraft` fuzzer checking typed writes,
//! `List<Record>` schema enforcement, ingress draining, checked arithmetic faults, and atomic rollback.

use std::{collections::BTreeMap, sync::Arc};

use fret_core::{UiTree, observe::SnapshotMode};
use fret_data::{
    BlueprintDraft, BlueprintEntry, DataStore, MountId, NodeAddress, PatchOp, PropExpr,
    SandboxPolicy, SourceSpan, UiValue, parse_blueprint,
};

use crate::MAX_INPUT_BYTES;

/// Summary of one [`data_patch`] fuzz execution.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DataPatchReport {
    /// Store writes attempted.
    pub writes: usize,
    /// Writes rejected (non-finite, wrong type, or read-only computed).
    pub rejected_writes: usize,
    /// Patch batches accepted.
    pub patches_accepted: usize,
    /// Patch batches rejected and verified against exact rollback snapshots.
    pub patches_rolled_back: usize,
    /// Ingress drains executed.
    pub ingress_drains: usize,
}

const FIXTURE: &str = r#"@fret(1)

struct Row { id: Int; title: String }

state count: Int = 1
state divisor: Int = 2
state ratio: Float = 0.5
state label: String = "ready"
state rows: List<Row> = [{ id: 1, title: "alpha" }, { id: 2, title: "beta" }]
computed doubled: Int = count * 2
computed quotient: Float = count / divisor

template Main {
    box &root {
        width: 240px;
        text &summary {
            value: f"{label}:{doubled}/{quotient}";
        }
        for row in (rows) key (row.id) {
            text {
                value: row.title;
            }
        }
    }
}
"#;

/// Drives bounded reactive store writes, ingress submissions, `BlueprintDraft::apply` patch
/// mutations (both valid and policy-violating), and verifies exact rollback & derived consistency.
pub fn data_patch(input: &[u8]) -> Option<DataPatchReport> {
    if input.len() > MAX_INPUT_BYTES || input.is_empty() {
        return None;
    }

    let document = parse_blueprint(FIXTURE).expect("data_patch fixture parses");
    let mut draft = BlueprintDraft::new(document);
    let namespace = MountId("mod.fuzz".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_patch_ops_per_batch = 3;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .expect("data_patch fixture mounts");
    let ingress = store.enable_ingress();

    let count_path = store
        .find_path(&namespace.qualify("count"))
        .expect("count path");
    let divisor_path = store
        .find_path(&namespace.qualify("divisor"))
        .expect("divisor path");
    let ratio_path = store
        .find_path(&namespace.qualify("ratio"))
        .expect("ratio path");
    let label_path = store
        .find_path(&namespace.qualify("label"))
        .expect("label path");
    let rows_path = store
        .find_path(&namespace.qualify("rows"))
        .expect("rows path");
    let doubled_path = store
        .find_path(&namespace.qualify("doubled"))
        .expect("doubled path");

    let mut report = DataPatchReport::default();
    let mut cursor = 0usize;

    while cursor + 2 <= input.len()
        && report.writes + report.patches_accepted + report.patches_rolled_back < 64
    {
        let op = input[cursor];
        let arg = input[cursor + 1];
        cursor += 2;

        match op % 9 {
            0 => {
                // Valid Int write to `count`, verify `doubled` tracks `count * 2` after flush.
                let next = i64::from(arg as i8);
                let _ = store.set(count_path, UiValue::I64(next));
                let _ = store.flush(&mut tree);
                report.writes += 1;
                if let Some(UiValue::I64(cur)) = store.get(count_path) {
                    assert_eq!(
                        store.get(doubled_path),
                        Some(&UiValue::I64(cur.saturating_mul(2))),
                        "computed `doubled` must stay consistent with `count`",
                    );
                }
            }
            1 => {
                // Write divisor (including 0 to trigger checked zero-divisor fault without panicking).
                let d = match arg % 4 {
                    0 => 0i64,
                    1 => 1,
                    2 => -3,
                    _ => i64::from(arg),
                };
                let _ = store.set(divisor_path, UiValue::I64(d));
                let _ = store.flush(&mut tree);
                report.writes += 1;
            }
            2 => {
                // Attempt non-finite Float writes (NaN/Inf/-Inf) — store MUST reject them!
                let val = match arg % 4 {
                    0 => f64::NAN,
                    1 => f64::INFINITY,
                    2 => f64::NEG_INFINITY,
                    _ => f64::from(arg) / 10.0,
                };
                let before = store.get(ratio_path).cloned();
                let changed = store.set(ratio_path, UiValue::F64(val));
                report.writes += 1;
                if !val.is_finite() {
                    assert!(!changed, "DataStore must reject non-finite F64 write {val}");
                    assert_eq!(store.get(ratio_path), before.as_ref());
                    report.rejected_writes += 1;
                }
            }
            3 => {
                // Attempt writing directly to a read-only computed path — MUST be rejected.
                let before = store.get(doubled_path).cloned();
                let changed = store.set(doubled_path, UiValue::I64(999));
                report.writes += 1;
                assert!(!changed, "computed path must reject direct writes");
                assert_eq!(store.get(doubled_path), before.as_ref());
                report.rejected_writes += 1;
            }
            4 => {
                // Attempt valid or type-mismatched `rows` List<Record> write.
                let valid = arg & 1 == 0;
                let before = store.get(rows_path).cloned();
                let candidate = if valid {
                    let row_count = usize::from(arg % 4);
                    let list: Vec<UiValue> = (0..row_count)
                        .map(|i| {
                            let mut fields = BTreeMap::new();
                            fields.insert("id".into(), UiValue::I64(i as i64 + 1));
                            fields.insert(
                                "title".into(),
                                UiValue::Str(format!("item-{i}-{arg}").into()),
                            );
                            UiValue::Object(Arc::new(fields))
                        })
                        .collect();
                    UiValue::List(Arc::from(list))
                } else {
                    // Wrong schema: `id` is Str instead of Int.
                    let mut bad_fields = BTreeMap::new();
                    bad_fields.insert("id".into(), UiValue::Str("bad".into()));
                    bad_fields.insert("title".into(), UiValue::I64(7));
                    UiValue::List(Arc::from(vec![UiValue::Object(Arc::new(bad_fields))]))
                };
                let changed = store.set(rows_path, candidate);
                let _ = store.flush(&mut tree);
                report.writes += 1;
                if !valid {
                    assert!(!changed, "mismatched List<Record> write must be rejected");
                    assert_eq!(store.get(rows_path), before.as_ref());
                    report.rejected_writes += 1;
                }
            }
            5 => {
                // Submit through ingress queue and drain.
                ingress.submit(label_path, UiValue::Str(format!("ing-{arg}").into()));
                ingress.submit(
                    ratio_path,
                    UiValue::F64(if arg & 1 == 0 { f64::NAN } else { 1.25 }),
                );
                let _ = store.drain_ingress();
                let _ = store.flush(&mut tree);
                report.ingress_drains += 1;
            }
            6 => {
                // Apply a valid sandboxed PatchOp (update local state or width on `&root`).
                let ops = if arg & 1 == 0 {
                    vec![PatchOp::SetLocalState {
                        path: "label".into(),
                        value: UiValue::Str(format!("patched-{arg}").into()),
                    }]
                } else {
                    vec![PatchOp::UpdateProps {
                        target: NodeAddress::Anchor {
                            file_id: 0,
                            name: "root".into(),
                        },
                        props: vec![BlueprintEntry {
                            name: Some("width".into()),
                            value: PropExpr::Literal(UiValue::Length(
                                fret_core::layout::Length::Px(120.0 + f32::from(arg)),
                            )),
                            annotation: None,
                            span: SourceSpan::default(),
                        }],
                    }]
                };
                let source_before = draft.clone();
                let tree_before = tree.snapshot(SnapshotMode::Public);
                let store_before = store.snapshot();
                match draft.apply(&mut tree, &mut store, &mut mounted, &policy, ops) {
                    Ok(()) => report.patches_accepted += 1,
                    Err(_) => {
                        assert_eq!(draft.source(), source_before.source());
                        assert_eq!(
                            BlueprintDraft::from_mounted(&mounted).source(),
                            source_before.source(),
                        );
                        assert_eq!(tree.snapshot(SnapshotMode::Public), tree_before);
                        assert_eq!(store.snapshot(), store_before);
                        report.patches_rolled_back += 1;
                    }
                }
            }
            7 => {
                // Apply an intentionally invalid PatchOp batch (batch overflow or unknown anchor)
                // and assert 100% atomic rollback across draft, mounted, tree, and store!
                let ops = if arg & 1 == 0 {
                    (0..4)
                        .map(|i| PatchOp::SetLocalState {
                            path: "count".into(),
                            value: UiValue::I64(i),
                        })
                        .collect()
                } else {
                    vec![PatchOp::RemoveNode {
                        target: NodeAddress::Anchor {
                            file_id: 0,
                            name: "nonexistent_anchor".into(),
                        },
                    }]
                };
                let source_before = draft.clone();
                let tree_before = tree.snapshot(SnapshotMode::Public);
                let store_before = store.snapshot();
                let result = draft.apply(&mut tree, &mut store, &mut mounted, &policy, ops);
                assert!(result.is_err(), "invalid patch batch must be rejected");
                assert_eq!(draft.source(), source_before.source());
                assert_eq!(
                    BlueprintDraft::from_mounted(&mounted).source(),
                    source_before.source(),
                );
                assert_eq!(tree.snapshot(SnapshotMode::Public), tree_before);
                assert_eq!(store.snapshot(), store_before);
                report.patches_rolled_back += 1;
            }
            _ => {
                let _ = store.flush(&mut tree);
            }
        }
    }

    Some(report)
}
