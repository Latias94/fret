use fret_data::schema::BindingMode;
use fret_syntax::{SyntaxKind, parse};
use fret_tooling::native::patch::*;
use fret_tooling::{Source, native::standard_descriptor_catalog};

const URI: &str = "components/dialog.fret";
const BASE: &str = "@fret(1)\nstate global: Int = 0\ntemplate Dialog {\n    param size: Int = 2\n    state count: Int = 1\n    computed total: Int = count + size\n    box &panel {\n        opacity: 0.8\n        /// first documentation\n        box &first @part(track) {} // first trailing\n        box &second {}\n        box &third {}\n    }\n}\n";

fn snapshot(text: &str) -> NativePatchSnapshot {
    NativePatchSnapshot {
        entry: URI.into(),
        sources: [(URI.into(), Source::new(URI, text))].into(),
        catalog: standard_descriptor_catalog(),
        ..Default::default()
    }
}

fn target(kind: PatchRole, site: &[&str]) -> PatchTarget {
    PatchTarget {
        document: URI.into(),
        owner: "Dialog".into(),
        kind,
        site: site.iter().map(|name| (*name).into()).collect(),
        path: None,
        style: None,
        projection: None,
        edit_scope: None,
        batch_handle: None,
    }
}

fn panel() -> PatchTarget {
    target(PatchRole::Node, &["&panel"])
}
fn item(handle: &str) -> PatchTarget {
    target(PatchRole::Node, &["&panel", handle])
}

fn opacity() -> PatchTarget {
    let mut target = target(PatchRole::Property, &[]);
    let parsed = parse(BASE);
    let mut path = Vec::new();
    let mut node = parsed
        .root()
        .descendants()
        .find(|node| node.kind() == SyntaxKind::Property)
        .unwrap();
    while let Some(parent) = node.parent() {
        path.push(
            parent
                .children()
                .position(|child| child.range() == node.range() && child.kind() == node.kind())
                .unwrap(),
        );
        node = parent.clone();
    }
    path.reverse();
    target.path = Some(path);
    target
}

fn present(declaration: &str, binding: Option<BindingMode>) -> PatchExpect {
    PatchExpect {
        presence: PatchPresence::Present,
        declaration: Some(declaration.into()),
        binding,
    }
}

fn absent() -> PatchExpect {
    PatchExpect {
        presence: PatchPresence::Absent,
        declaration: None,
        binding: None,
    }
}

fn batch(snapshot: &NativePatchSnapshot, ops: Vec<NativePatchOp>) -> NativePatchBatch {
    NativePatchBatch {
        protocol: 2,
        baseline: snapshot.baseline(),
        ops,
    }
}

fn set() -> NativePatchOp {
    NativePatchOp::SetProperty {
        target: panel(),
        slot: PatchPropertySlot::Bare {
            property: "opacity".into(),
        },
        expect: present("opacity: 0.8", Some(BindingMode::Fixed)),
        replacement: "opacity: 0.9".into(),
    }
}

fn destination(handle: &str, previous: Option<&str>) -> PatchBefore {
    PatchBefore {
        parent: panel(),
        anchor: item(handle),
        previous: previous.map(item),
    }
}

fn role_expect(handle: &str) -> PatchNodeExpect {
    let node = parse(BASE)
        .root()
        .descendants()
        .find(|node| {
            node.kind() == SyntaxKind::Node && node.text().starts_with(&format!("box {handle} "))
        })
        .unwrap();
    PatchNodeExpect {
        kind: PatchRole::Node,
        digest: patch_declaration_digest(&node),
    }
}

fn apply(before: &str, operations: Vec<NativePatchOp>) -> (String, Vec<fret_tooling::TextEdit>) {
    let snapshot = snapshot(before);
    let plan = plan_native_patch(&snapshot, &batch(&snapshot, operations), None).unwrap();
    let edits = plan.edits[URI].clone();
    assert!(
        edits
            .windows(2)
            .all(|pair| pair[0].start < pair[1].start && pair[0].end <= pair[1].start)
    );
    let source = &snapshot.sources[URI];
    assert!(
        edits
            .iter()
            .all(|edit| source.position(edit.start).is_some()
                && source.position(edit.end).is_some()
                && edit.end - edit.start < before.len())
    );
    let after = source.apply(source.version(), &edits).unwrap();
    assert_eq!(&after, &plan.drafts[URI]);
    assert!(parse(after.text()).is_ok());
    (after.text().into(), edits)
}

#[test]
fn property_patch_uses_protocol_example_and_one_changed_byte() {
    let (text, edits) = apply(BASE, vec![set()]);
    assert_eq!(text, BASE.replace("0.8", "0.9"));
    assert_eq!(edits[0].end - edits[0].start, 1);
    let snapshot = snapshot(BASE);
    let json = format!(
        r#"{{"protocol":2,"baseline":"{}","ops":[{{"op":"SetProperty","target":{{"document":"{URI}","owner":"Dialog","site":["&panel"],"kind":"node"}},"slot":{{"kind":"bare","property":"opacity"}},"expect":{{"presence":"present","declaration":"opacity: 0.8","binding":"fixed"}},"replacement":"opacity: 0.9"}}]}}"#,
        snapshot.baseline()
    );
    assert_eq!(
        serde_json::from_str::<NativePatchBatch>(&json).unwrap(),
        batch(&snapshot, vec![set()])
    );
}

#[test]
fn typed_state_default_and_computed_updates_share_one_baseline() {
    let root = target(PatchRole::Template, &[]);
    let (after, edits) = apply(
        BASE,
        vec![
            NativePatchOp::UpdateState {
                target: root.clone(),
                name: "count".into(),
                expect: present("state count: Int = 1", None),
                replacement: "state count: Int = 3".into(),
            },
            NativePatchOp::UpdateDefault {
                target: root.clone(),
                name: "size".into(),
                expect: present("2", None),
                replacement: "4".into(),
            },
            NativePatchOp::UpdateComputed {
                target: root,
                name: "total".into(),
                expect: present("computed total: Int = count + size", None),
                replacement: "computed total: Int = count - size".into(),
            },
        ],
    );
    assert_eq!(edits.len(), 3);
    assert!(after.contains("state count: Int = 3"));
    assert!(after.contains("param size: Int = 4"));
    assert!(after.contains("computed total: Int = count - size"));
}

#[test]
fn adds_a_public_endpoint_as_an_attachment() {
    let (after, _) = apply(
        BASE,
        vec![NativePatchOp::AddEndpoint {
            target: item("&first"),
            endpoint: "track".into(),
            expect: absent(),
            replacement: "@export-part(track, cardinality: one)".into(),
        }],
    );
    assert!(after.contains("@export-part(track, cardinality: one)"));
    assert!(after.contains("// first trailing"));
}

#[test]
fn insert_handles_can_receive_baseline_absent_properties() {
    let mut created = target(PatchRole::Node, &[]);
    created.batch_handle = Some("new-node".into());
    let (after, _) = apply(
        BASE,
        vec![
            NativePatchOp::InsertBefore {
                expect: Box::new(destination("&third", Some("&second"))),
                replacement: "box &inserted {}".into(),
                handle: Some("new-node".into()),
            },
            NativePatchOp::SetProperty {
                target: created,
                slot: PatchPropertySlot::Bare {
                    property: "opacity".into(),
                },
                expect: absent(),
                replacement: "opacity: 0.5".into(),
            },
        ],
    );
    assert!(after.find("&inserted").unwrap() < after.find("&third").unwrap());
    assert!(after.contains("opacity: 0.5"));
}

#[test]
fn move_preserves_owned_doc_and_trailing_comments() {
    let (after, edits) = apply(
        BASE,
        vec![NativePatchOp::Move {
            target: item("&first"),
            expect: Box::new(PatchNeighbors {
                parent: panel(),
                previous: Some(opacity()),
                next: Some(item("&second")),
            }),
            destination: Box::new(destination("&third", Some("&second"))),
        }],
    );
    assert_eq!(edits.len(), 2);
    assert!(after.find("&second").unwrap() < after.find("/// first documentation").unwrap());
    assert!(after.find("// first trailing").unwrap() < after.find("&third").unwrap());
    assert_eq!(after.matches("first documentation").count(), 1);
    assert_eq!(after.matches("first trailing").count(), 1);
}

#[test]
fn removes_and_replaces_by_role_and_digest() {
    let (after, _) = apply(
        BASE,
        vec![
            NativePatchOp::Remove {
                target: item("&second"),
                expect: role_expect("&second"),
            },
            NativePatchOp::Replace {
                target: item("&third"),
                expect: role_expect("&third"),
                replacement: "box &new_third {}".into(),
            },
        ],
    );
    assert!(!after.contains("&second"));
    assert!(after.contains("&new_third"));
    assert!(after.contains("&first"));
}

#[test]
fn stale_ambiguous_and_conflicting_batches_are_distinct() {
    let original = snapshot(BASE);
    let changed = snapshot(&BASE.replace("0.8", "0.2"));
    assert!(matches!(
        plan_native_patch(&changed, &batch(&original, vec![set()]), None),
        Err(NativePatchError::Stale)
    ));
    let duplicate = snapshot(&BASE.replace("box &second", "box &panel"));
    let mut repeated = item("&panel");
    repeated.site = vec!["&panel", "&panel"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let ambiguous = snapshot(&BASE.replace("box &third", "box &second"));
    let remove = NativePatchOp::Remove {
        target: item("&second"),
        expect: role_expect("&second"),
    };
    assert!(matches!(
        plan_native_patch(&ambiguous, &batch(&ambiguous, vec![remove]), None),
        Err(NativePatchError::Ambiguous(_))
    ));
    assert!(plan_native_patch(&duplicate, &batch(&duplicate, vec![set()]), None).is_ok());
    assert!(matches!(
        plan_native_patch(&original, &batch(&original, vec![set(), set()]), None),
        Err(NativePatchError::Conflict(_))
    ));
    let mut missing = item("&missing");
    missing.kind = PatchRole::Node;
    let op = NativePatchOp::SetProperty {
        target: missing,
        slot: PatchPropertySlot::Bare {
            property: "opacity".into(),
        },
        expect: absent(),
        replacement: "opacity: 0.5".into(),
    };
    assert!(matches!(
        plan_native_patch(&original, &batch(&original, vec![op]), None),
        Err(NativePatchError::Conflict(_))
    ));
}

#[test]
fn parent_deletion_child_write_and_moved_destination_are_conflicts() {
    let baseline = snapshot(BASE);
    let remove = NativePatchOp::Remove {
        target: panel(),
        expect: role_expect("&panel"),
    };
    assert!(matches!(
        plan_native_patch(&baseline, &batch(&baseline, vec![set(), remove]), None),
        Err(NativePatchError::Conflict(_))
    ));
    let insert = NativePatchOp::InsertBefore {
        expect: Box::new(destination("&third", Some("&second"))),
        replacement: "box &new {}".into(),
        handle: None,
    };
    let move_anchor = NativePatchOp::Move {
        target: item("&third"),
        expect: Box::new(PatchNeighbors {
            parent: panel(),
            previous: Some(item("&second")),
            next: None,
        }),
        destination: Box::new(destination("&second", Some("&first"))),
    };
    assert!(matches!(
        plan_native_patch(
            &baseline,
            &batch(&baseline, vec![insert, move_anchor]),
            None
        ),
        Err(NativePatchError::Conflict(_))
    ));
}

#[test]
fn semantic_callback_rejection_is_atomic() {
    let baseline = snapshot(BASE);
    let mut visited = false;
    let mut validate = |candidate: &BTreeMap<String, String>| {
        assert!(candidate[URI].contains("opacity: 0.9"));
        visited = true;
        Err("controller rejects candidate".into())
    };
    assert!(matches!(
        plan_native_patch(
            &baseline,
            &batch(&baseline, vec![set()]),
            Some(&mut validate)
        ),
        Err(NativePatchError::Conflict(_))
    ));
    assert!(visited);
    assert_eq!(baseline.sources[URI].text(), BASE);
}

#[test]
fn approval_requires_one_validation_of_the_complete_candidate_snapshot() {
    let mut snapshot = snapshot(BASE);
    let peer = "components/peer.fret";
    let untouched = "components/untouched.fret";
    snapshot
        .sources
        .insert(peer.into(), Source::new(peer, BASE));
    snapshot
        .sources
        .insert(untouched.into(), Source::new(untouched, "@fret(1)\n"));
    let mut bad = set();
    let NativePatchOp::SetProperty {
        target,
        replacement,
        ..
    } = &mut bad
    else {
        unreachable!()
    };
    target.document = peer.into();
    *replacement = "opacity: \"bad\"".into();
    let preview =
        plan_native_patch(&snapshot, &batch(&snapshot, vec![set(), bad.clone()]), None).unwrap();
    assert!(preview.approval.is_none());
    let mut calls = 0;
    let mut validate = |candidate: &BTreeMap<String, String>| {
        calls += 1;
        assert_eq!(candidate.len(), 3);
        assert_eq!(candidate[untouched], "@fret(1)\n");
        assert!(candidate[URI].contains("opacity: 0.9"));
        if candidate[peer] == candidate[URI] {
            Ok(())
        } else {
            Err("opacity differs across projections".into())
        }
    };
    assert!(
        plan_native_patch(
            &snapshot,
            &batch(&snapshot, vec![set(), bad]),
            Some(&mut validate)
        )
        .is_err()
    );
    let mut good = set();
    if let NativePatchOp::SetProperty { target, .. } = &mut good {
        target.document = peer.into();
    }
    let approved = plan_native_patch(
        &snapshot,
        &batch(&snapshot, vec![set(), good]),
        Some(&mut validate),
    )
    .unwrap();
    assert!(approved.approval.is_some());
    assert_eq!(calls, 2);
}

#[test]
fn compact_body_append_separates_properties_states_and_computed_values() {
    let owner = target(PatchRole::Template, &[]);
    for (body, op, expected) in [
        (
            "box &panel { opacity: 0.8 }",
            NativePatchOp::SetProperty {
                target: panel(),
                slot: PatchPropertySlot::Bare {
                    property: "width".into(),
                },
                expect: absent(),
                replacement: "width: 12px".into(),
            },
            "width: 12px",
        ),
        (
            "state original: Int = 1",
            NativePatchOp::UpdateState {
                target: owner.clone(),
                name: "count".into(),
                expect: absent(),
                replacement: "state count: Int = 2".into(),
            },
            "state count: Int = 2",
        ),
        (
            "computed original: Int = 1",
            NativePatchOp::UpdateComputed {
                target: owner,
                name: "total".into(),
                expect: absent(),
                replacement: "computed total: Int = 2".into(),
            },
            "computed total: Int = 2",
        ),
    ] {
        let (draft, _) = apply(
            &format!("@fret(1)\r\ntemplate Dialog {{ {body} }}\r\n"),
            vec![op],
        );
        assert!(
            draft.contains(&format!("\r\n    {expected}\r\n")),
            "{draft:?}"
        );
    }
}

#[test]
fn structural_changes_reject_new_ambiguity_but_allow_existing_ambiguity() {
    let insert = |replacement: &str| NativePatchOp::InsertBefore {
        expect: Box::new(destination("&second", Some("&first"))),
        replacement: replacement.into(),
        handle: None,
    };
    let original = snapshot(BASE);
    for op in [
        insert("box &second {}"),
        NativePatchOp::Replace {
            target: item("&first"),
            expect: role_expect("&first"),
            replacement: "box &second {}".into(),
        },
    ] {
        assert!(matches!(
            plan_native_patch(&original, &batch(&original, vec![op]), None),
            Err(NativePatchError::Ambiguous(_))
        ));
    }
    let existing = snapshot(&BASE.replace("box &third {}", "box &third {}\n        box &third {}"));
    assert!(
        plan_native_patch(
            &existing,
            &batch(&existing, vec![insert("box &new {}")]),
            None
        )
        .is_ok()
    );
}

#[test]
fn inserting_a_new_handle_cannot_duplicate_an_existing_anchor() {
    let original = snapshot(&BASE.replace("box &second {}", "box &second @anchor(\"stable\") {}"));
    let operation = NativePatchOp::InsertBefore {
        expect: Box::new(destination("&second", Some("&first"))),
        replacement: "box &new @anchor(\"stable\") {}".into(),
        handle: None,
    };
    assert!(matches!(
        plan_native_patch(&original, &batch(&original, vec![operation]), None),
        Err(NativePatchError::Ambiguous(_))
    ));
}

#[test]
fn moving_into_a_compact_block_keeps_doc_comment_ownership_on_the_next_move() {
    let original = "@fret(1)\ntemplate Dialog {\n    box &panel {\n        /// moved docs\n        box &first {}\n        box &second {}\n    }\n    box &dest { box &anchor {} }\n}\n";
    let dest = target(PatchRole::Node, &["&dest"]);
    let anchor = target(PatchRole::Node, &["&dest", "&anchor"]);
    let moved = target(PatchRole::Node, &["&dest", "&first"]);
    let (draft, _) = apply(
        original,
        vec![NativePatchOp::Move {
            target: item("&first"),
            expect: Box::new(PatchNeighbors {
                parent: panel(),
                previous: None,
                next: Some(item("&second")),
            }),
            destination: Box::new(PatchBefore {
                parent: dest.clone(),
                anchor: anchor.clone(),
                previous: None,
            }),
        }],
    );
    let formatted = fret_tooling::native::format_native_source(&draft).unwrap();
    assert!(
        formatted.contains("\n        /// moved docs\n        box &first"),
        "{formatted}"
    );
    let (returned, _) = apply(
        &formatted,
        vec![NativePatchOp::Move {
            target: moved,
            expect: Box::new(PatchNeighbors {
                parent: dest,
                previous: None,
                next: Some(anchor),
            }),
            destination: Box::new(destination("&second", None)),
        }],
    );
    assert!(
        returned
            .split_once("box &dest")
            .unwrap()
            .0
            .contains("        /// moved docs\n        box &first"),
        "{returned}"
    );
    assert_eq!(returned.matches("/// moved docs").count(), 1);
}

#[test]
fn replacement_rejects_leading_and_trailing_comments() {
    let original = snapshot(BASE);
    for replacement in [
        "/// new docs\nbox &new {}",
        "box &new {} // trailing",
        "/* leading */ box &new {}",
    ] {
        let operation = NativePatchOp::Replace {
            target: item("&first"),
            expect: role_expect("&first"),
            replacement: replacement.into(),
        };
        assert!(
            matches!(plan_native_patch(&original, &batch(&original, vec![operation]), None), Err(NativePatchError::Conflict(message)) if message.contains("outer comments"))
        );
    }
}

#[test]
fn structural_replacements_preserve_unchanged_runs_and_reject_duplicate_slots() {
    let before = BASE.replace(
        "box &third {}",
        "box &third { width: 12; opacity: 0.2; height: 24 }",
    );
    let digest = parse(&before)
        .root()
        .descendants()
        .find(|node| node.kind() == SyntaxKind::Node && node.text().starts_with("box &third"))
        .map(|node| PatchNodeExpect {
            kind: PatchRole::Node,
            digest: patch_declaration_digest(&node),
        })
        .unwrap();
    let replace = |replacement: &str| NativePatchOp::Replace {
        target: item("&third"),
        expect: digest.clone(),
        replacement: replacement.into(),
    };
    let (after, edits) = apply(
        &before,
        vec![replace(
            "box &third { width: 18; opacity: 0.2; height: 26 }",
        )],
    );
    assert_eq!(
        after,
        before
            .replace("width: 12", "width: 18")
            .replace("height: 24", "height: 26")
    );
    assert_eq!(edits.len(), 2);
    assert!(edits.iter().all(|edit| edit.end - edit.start == 1));

    let snapshot = snapshot(&before);
    let invalid = batch(
        &snapshot,
        vec![replace("box &third { width: 18; opacity: 0.2; width: 26 }")],
    );
    assert!(matches!(
        plan_native_patch(&snapshot, &invalid, None),
        Err(NativePatchError::Conflict(_))
    ));
}

#[test]
fn checked_patch_runs_real_fret_data_native_compiler() {
    use fret_tooling::native::patch::plan_native_patch_checked;

    let doc = r#"@fret(1)
template Dialog {
    box &panel {
        width: 120px
    }
}
"#;
    let snap = snapshot(doc);
    let valid_batch = batch(
        &snap,
        vec![NativePatchOp::SetProperty {
            target: panel(),
            slot: PatchPropertySlot::Bare {
                property: "width".into(),
            },
            expect: present("width: 120px", Some(BindingMode::Fixed)),
            replacement: "width: 240px".into(),
        }],
    );
    let plan = plan_native_patch_checked(&snap, &valid_batch, &[]).expect("valid compile check");
    assert!(plan.approval.is_some());
    assert!(plan.drafts[&snap.entry].text().contains("width: 240px"));

    let invalid_batch = batch(
        &snap,
        vec![NativePatchOp::SetProperty {
            target: panel(),
            slot: PatchPropertySlot::Bare {
                property: "width".into(),
            },
            expect: present("width: 120px", Some(BindingMode::Fixed)),
            replacement: "width: $(missing_token)".into(),
        }],
    );
    assert!(matches!(
        plan_native_patch_checked(&snap, &invalid_batch, &[]),
        Err(NativePatchError::Conflict(_))
    ));
}
use std::collections::BTreeMap;
