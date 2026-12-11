//! Generative reactive `DataStore` + `@fret(1)` transactional reload fuzzer checking typed writes,
//! `List<Row>` schema enforcement, ingress draining, checked arithmetic faults, and atomic rollback.

use std::{collections::BTreeMap, sync::Arc};

use fret_core::{UiTree, observe::SnapshotMode};
use fret_data::{
    BlueprintDraft, DataStore, MountId, SandboxPolicy, UiValue, parse_blueprint,
    patch::patch_blueprint,
};

use crate::MAX_INPUT_BYTES;

/// Summary of one [`data_patch`] fuzz execution.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DataPatchReport {
    /// Store writes attempted.
    pub writes: usize,
    /// Writes rejected (non-finite, wrong type, or read-only computed).
    pub rejected_writes: usize,
    /// Transactional reloads accepted.
    pub patches_accepted: usize,
    /// Transactional reloads rejected and verified against exact rollback snapshots.
    pub patches_rolled_back: usize,
    /// Ingress drains executed.
    pub ingress_drains: usize,
}

fn fixture(width_px: u16, extra_body: &str) -> String {
    format!(
        r#"@fret(1)

struct Row {{ id: Int, title: String }}

extern readonly count: Int = "fuzz.count"
extern readonly divisor: Int = "fuzz.divisor"
extern readonly ratio: Number = "fuzz.ratio"
extern readonly label: String = "fuzz.label"
extern readonly rows: List<Row> = "fuzz.rows"
computed doubled: Int = count * 2
computed quotient: Number = count / divisor

export component Main() {{
    col &root(w: {width_px}px) {{
        text &doubled_view(f"{{doubled}}")
        text &summary(f"{{label}}/{{quotient}}")
        for row in rows key row.id {{
            text(row.title)
        }}
        {extra_body}
    }}
}}
"#
    )
}

/// Drives bounded reactive store writes, ingress submissions, and `@fret(1)` live reload
/// mutations (both valid and policy-violating), verifying exact rollback & derived consistency.
pub fn data_patch(input: &[u8]) -> Option<DataPatchReport> {
    if input.len() > MAX_INPUT_BYTES || input.is_empty() {
        return None;
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let namespace = MountId("mod.fuzz".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_nodes = 128;
    for path in [
        "fuzz.count",
        "fuzz.divisor",
        "fuzz.ratio",
        "fuzz.label",
        "fuzz.rows",
    ] {
        policy.allow_read(path);
    }

    let count_path = store.path("fuzz.count");
    let divisor_path = store.path("fuzz.divisor");
    let ratio_path = store.path("fuzz.ratio");
    let label_path = store.path("fuzz.label");
    let rows_path = store.path("fuzz.rows");
    assert!(store.set(count_path, UiValue::I64(1)));
    assert!(store.set(divisor_path, UiValue::I64(2)));
    assert!(store.set(ratio_path, UiValue::F64(0.5)));
    assert!(store.set(label_path, UiValue::from("ready")));
    let initial_rows = UiValue::List(Arc::from(vec![
        UiValue::Object(Arc::new(BTreeMap::from([
            ("id".into(), UiValue::I64(1)),
            ("title".into(), UiValue::from("alpha")),
        ]))),
        UiValue::Object(Arc::new(BTreeMap::from([
            ("id".into(), UiValue::I64(2)),
            ("title".into(), UiValue::from("beta")),
        ]))),
    ]));
    assert!(store.set(rows_path, initial_rows));

    let document = parse_blueprint(&fixture(240, "")).expect("data_patch fixture parses");
    let draft = BlueprintDraft::new(document);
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
                // Valid Int write to `count`, verify mounted summary reflects `count * 2`.
                let next = i64::from(arg as i8);
                let _ = store.set(count_path, UiValue::I64(next));
                let _ = mounted.flush(&mut tree, &mut store);
                report.writes += 1;
                if let Some(UiValue::I64(cur)) = store.get(count_path)
                    && let Some(doubled_node) = mounted.named_node("doubled_view")
                    && let Some(text) = tree.text_content(doubled_node)
                {
                    let doubled = cur.saturating_mul(2);
                    assert_eq!(
                        text.as_str(),
                        doubled.to_string(),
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
                let _ = mounted.flush(&mut tree, &mut store);
                report.writes += 1;
            }
            2 => {
                // Attempt non-finite Number writes (NaN/Inf/-Inf) — store MUST reject them!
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
                // Attempt type-mismatched write to `count` (String into Int) — MUST be rejected.
                let before = store.get(count_path).cloned();
                let changed = store.set(count_path, UiValue::from("wrong-type"));
                report.writes += 1;
                assert!(!changed, "typed extern path must reject mismatched writes");
                assert_eq!(store.get(count_path), before.as_ref());
                report.rejected_writes += 1;
            }
            4 => {
                // Attempt valid or type-mismatched `rows` List<Row> write.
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
                let _ = mounted.flush(&mut tree, &mut store);
                report.writes += 1;
                if !valid {
                    assert!(!changed, "mismatched List<Row> write must be rejected");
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
                let _ = mounted.flush(&mut tree, &mut store);
                report.ingress_drains += 1;
            }
            6 => {
                // Apply a valid sandboxed live reload updating `&root` width.
                let width = 120 + u16::from(arg);
                let replacement =
                    parse_blueprint(&fixture(width, "")).expect("valid reload fixture parses");
                let tree_before = tree.snapshot(SnapshotMode::Public);
                let store_before = store.snapshot();
                match patch_blueprint(&mut tree, &mut store, &mut mounted, replacement) {
                    Ok(()) => report.patches_accepted += 1,
                    Err(_) => {
                        assert_eq!(tree.snapshot(SnapshotMode::Public), tree_before);
                        assert_eq!(store.snapshot(), store_before);
                        report.patches_rolled_back += 1;
                    }
                }
            }
            7 => {
                // Apply an intentionally policy-violating reload (disallowed `viewport` or
                // node-quota overflow) and assert 100% atomic rollback across tree and store!
                let bad_body = if arg & 1 == 0 {
                    "viewport(w: 24px, h: 24px)".to_owned()
                } else {
                    (0..140)
                        .map(|i| format!("frame(key: \"over-{i}\", w: 4px, h: 4px)\n"))
                        .collect::<String>()
                };
                let replacement = parse_blueprint(&fixture(240, &bad_body))
                    .expect("policy-violating fixture parses");
                let tree_before = tree.snapshot(SnapshotMode::Public);
                let store_before = store.snapshot();
                let result = patch_blueprint(&mut tree, &mut store, &mut mounted, replacement);
                assert!(result.is_err(), "policy-violating reload must be rejected");
                assert_eq!(tree.snapshot(SnapshotMode::Public), tree_before);
                assert_eq!(store.snapshot(), store_before);
                report.patches_rolled_back += 1;
            }
            _ => {
                let _ = mounted.flush(&mut tree, &mut store);
            }
        }
    }

    Some(report)
}
