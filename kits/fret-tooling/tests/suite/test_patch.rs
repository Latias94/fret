use fret_data::schema::BindingMode;
use fret_syntax::{SyntaxKind, parse};
use fret_tooling::patch::*;
use fret_tooling::{Source, standard_descriptor_catalog};

const URI: &str = "components/dialog.fret";
const BASE: &str = "@fret(1)\nstate global: Int = 0\ncomponent Dialog(size: Int = 2) {\n    state count: Int = 1\n    computed total: Int = count + size\n    row &panel(opacity: 0.8) {\n        /// first documentation\n        box &first {} // first trailing\n        box &second {}\n        box &third {}\n    }\n}\n";

fn snapshot(text: &str) -> PatchSnapshot {
    PatchSnapshot {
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

fn at_path(text: &str, role: PatchRole, kind: SyntaxKind) -> PatchTarget {
    let mut target = target(role, &[]);
    let parsed = parse(text);
    let mut path = Vec::new();
    let mut node = parsed
        .root()
        .descendants()
        .find(|node| node.kind() == kind)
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

fn batch(snapshot: &PatchSnapshot, ops: Vec<PatchOp>) -> PatchBatch {
    PatchBatch {
        protocol: 2,
        baseline: snapshot.baseline(),
        ops,
    }
}

fn set() -> PatchOp {
    PatchOp::SetProperty {
        target: panel(),
        slot: PatchPropertySlot::Actual {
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
            node.kind() == SyntaxKind::Node
                && node.text().split_once(handle).is_some_and(|(head, rest)| {
                    matches!(head.trim(), "box" | "row") && rest.starts_with([' ', '('])
                })
        })
        .unwrap();
    PatchNodeExpect {
        kind: PatchRole::Node,
        digest: patch_declaration_digest(&node),
    }
}

fn apply(before: &str, operations: Vec<PatchOp>) -> (String, Vec<fret_tooling::TextEdit>) {
    let snapshot = snapshot(before);
    let plan = plan_patch(&snapshot, &batch(&snapshot, operations), None).unwrap();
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
        r#"{{"protocol":2,"baseline":"{}","ops":[{{"op":"SetProperty","target":{{"document":"{URI}","owner":"Dialog","site":["&panel"],"kind":"node"}},"slot":{{"kind":"actual","property":"opacity"}},"expect":{{"presence":"present","declaration":"opacity: 0.8","binding":"fixed"}},"replacement":"opacity: 0.9"}}]}}"#,
        snapshot.baseline()
    );
    assert_eq!(
        serde_json::from_str::<PatchBatch>(&json).unwrap(),
        batch(&snapshot, vec![set()])
    );
}

#[test]
fn typed_state_default_and_computed_updates_share_one_baseline() {
    let root = target(PatchRole::Component, &[]);
    let (after, edits) = apply(
        BASE,
        vec![
            PatchOp::UpdateState {
                target: root.clone(),
                name: "count".into(),
                expect: present("state count: Int = 1", None),
                replacement: "state count: Int = 3".into(),
            },
            PatchOp::UpdateDefault {
                target: root.clone(),
                name: "size".into(),
                expect: present("2", None),
                replacement: "4".into(),
            },
            PatchOp::UpdateComputed {
                target: root,
                name: "total".into(),
                expect: present("computed total: Int = count + size", None),
                replacement: "computed total: Int = count - size".into(),
            },
        ],
    );
    assert_eq!(edits.len(), 3);
    assert!(after.contains("state count: Int = 3"));
    assert!(after.contains("component Dialog(size: Int = 4)"));
    assert!(after.contains("computed total: Int = count - size"));
}

#[test]
fn adds_a_public_endpoint_as_an_attachment() {
    let op = PatchOp::AddEndpoint {
        target: item("&first"),
        endpoint: "track".into(),
        expect: absent(),
        replacement: "as export part track: Skin<Paint>".into(),
    };
    let (after, _) = apply(BASE, vec![op.clone()]);
    assert_eq!(
        after,
        BASE.replace(
            "box &first {}",
            "box &first as export part track: Skin<Paint> {}"
        )
    );
    let snapshot = snapshot(&after);
    assert!(plan_patch(&snapshot, &batch(&snapshot, vec![op]), None).is_err());
}

#[test]
fn insert_handles_can_receive_baseline_absent_properties() {
    let mut created = target(PatchRole::Node, &[]);
    created.batch_handle = Some("new-node".into());
    let (after, _) = apply(
        BASE,
        vec![
            PatchOp::InsertBefore {
                expect: Box::new(destination("&third", Some("&second"))),
                replacement: "box &inserted {}".into(),
                handle: Some("new-node".into()),
            },
            PatchOp::SetProperty {
                target: created,
                slot: PatchPropertySlot::Actual {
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
        vec![PatchOp::Move {
            target: item("&first"),
            expect: Box::new(PatchNeighbors {
                parent: panel(),
                previous: None,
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
            PatchOp::Remove {
                target: item("&second"),
                expect: role_expect("&second"),
            },
            PatchOp::Replace {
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
        plan_patch(&changed, &batch(&original, vec![set()]), None),
        Err(PatchError::Stale)
    ));
    let duplicate = snapshot(&BASE.replace("box &second", "box &panel"));
    let ambiguous = snapshot(&BASE.replace("box &third", "box &second"));
    let remove = PatchOp::Remove {
        target: item("&second"),
        expect: role_expect("&second"),
    };
    assert!(matches!(
        plan_patch(&ambiguous, &batch(&ambiguous, vec![remove]), None),
        Err(PatchError::Ambiguous(_))
    ));
    assert!(plan_patch(&duplicate, &batch(&duplicate, vec![set()]), None).is_ok());
    assert!(matches!(
        plan_patch(&original, &batch(&original, vec![set(), set()]), None),
        Err(PatchError::Conflict(_))
    ));
    let mut missing = item("&missing");
    missing.kind = PatchRole::Node;
    let op = PatchOp::SetProperty {
        target: missing,
        slot: PatchPropertySlot::Actual {
            property: "opacity".into(),
        },
        expect: absent(),
        replacement: "opacity: 0.5".into(),
    };
    assert!(matches!(
        plan_patch(&original, &batch(&original, vec![op]), None),
        Err(PatchError::Conflict(_))
    ));
}

#[test]
fn parent_deletion_child_write_and_moved_destination_are_conflicts() {
    let baseline = snapshot(BASE);
    let remove = PatchOp::Remove {
        target: panel(),
        expect: role_expect("&panel"),
    };
    assert!(matches!(
        plan_patch(&baseline, &batch(&baseline, vec![set(), remove]), None),
        Err(PatchError::Conflict(_))
    ));
    let insert = PatchOp::InsertBefore {
        expect: Box::new(destination("&third", Some("&second"))),
        replacement: "box &new {}".into(),
        handle: None,
    };
    let move_anchor = PatchOp::Move {
        target: item("&third"),
        expect: Box::new(PatchNeighbors {
            parent: panel(),
            previous: Some(item("&second")),
            next: None,
        }),
        destination: Box::new(destination("&second", Some("&first"))),
    };
    assert!(matches!(
        plan_patch(
            &baseline,
            &batch(&baseline, vec![insert, move_anchor]),
            None
        ),
        Err(PatchError::Conflict(_))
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
        plan_patch(
            &baseline,
            &batch(&baseline, vec![set()]),
            Some(&mut validate)
        ),
        Err(PatchError::Conflict(_))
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
    let PatchOp::SetProperty {
        target,
        replacement,
        ..
    } = &mut bad
    else {
        unreachable!()
    };
    target.document = peer.into();
    *replacement = "opacity: \"bad\"".into();
    let preview = plan_patch(&snapshot, &batch(&snapshot, vec![set(), bad.clone()]), None).unwrap();
    assert!(preview.approval.is_none());
    let mut calls = 0;
    let mut validate = |candidate: &BTreeMap<String, String>| {
        calls += 1;
        assert_eq!(candidate.len(), 3);
        assert_eq!(candidate[untouched], "@fret(1)\n");
        assert!(candidate[URI].contains("opacity: 0.9"));
        if candidate[peer] == candidate[URI] {
            Ok(fret_tooling::sha256(b"verified imports"))
        } else {
            Err("opacity differs across projections".into())
        }
    };
    assert!(
        plan_patch(
            &snapshot,
            &batch(&snapshot, vec![set(), bad]),
            Some(&mut validate)
        )
        .is_err()
    );
    let mut good = set();
    if let PatchOp::SetProperty { target, .. } = &mut good {
        target.document = peer.into();
    }
    let approved = plan_patch(
        &snapshot,
        &batch(&snapshot, vec![set(), good]),
        Some(&mut validate),
    )
    .unwrap();
    assert!(approved.approval.is_some());
    assert_eq!(calls, 2);
}

#[test]
fn compact_component_body_append_separates_states_and_computed_values() {
    let owner = target(PatchRole::Component, &[]);
    for (body, op, expected) in [
        (
            "state original: Int = 1",
            PatchOp::UpdateState {
                target: owner.clone(),
                name: "count".into(),
                expect: absent(),
                replacement: "state count: Int = 2".into(),
            },
            "state count: Int = 2",
        ),
        (
            "computed original: Int = 1",
            PatchOp::UpdateComputed {
                target: owner,
                name: "total".into(),
                expect: absent(),
                replacement: "computed total: Int = 2".into(),
            },
            "computed total: Int = 2",
        ),
    ] {
        let (draft, _) = apply(
            &format!("@fret(1)\r\ncomponent Dialog() {{ {body} }}\r\n"),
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
    let insert = |replacement: &str| PatchOp::InsertBefore {
        expect: Box::new(destination("&second", Some("&first"))),
        replacement: replacement.into(),
        handle: None,
    };
    let original = snapshot(BASE);
    for op in [
        insert("box &second {}"),
        PatchOp::Replace {
            target: item("&first"),
            expect: role_expect("&first"),
            replacement: "box &second {}".into(),
        },
    ] {
        assert!(matches!(
            plan_patch(&original, &batch(&original, vec![op]), None),
            Err(PatchError::Ambiguous(_))
        ));
    }
    let existing = snapshot(&BASE.replace("box &third {}", "box &third {}\n        box &third {}"));
    assert!(
        plan_patch(
            &existing,
            &batch(&existing, vec![insert("box &new {}")]),
            None
        )
        .is_ok()
    );
}

#[test]
fn patches_a_record_path_and_a_when_property_by_cst_site() {
    let base = "@fret(1)\ncomponent Dialog() { row &panel(border: { color: #fff }) { when .hover { opacity: 0.8 } } }\n";
    let (after, edits) = apply(
        base,
        vec![
            PatchOp::SetProperty {
                target: panel(),
                slot: PatchPropertySlot::Actual {
                    property: "border.color".into(),
                },
                expect: present("color: #fff", None),
                replacement: "color: #abc".into(),
            },
            PatchOp::SetProperty {
                target: at_path(base, PatchRole::WhenBlock, SyntaxKind::WhenBlock),
                slot: PatchPropertySlot::Bare {
                    property: "opacity".into(),
                },
                expect: present("opacity: 0.8", Some(BindingMode::Fixed)),
                replacement: "opacity: 0.9".into(),
            },
        ],
    );
    assert_eq!(edits.len(), 2);
    assert_eq!(after, base.replace("#fff", "#abc").replace("0.8", "0.9"));
}

#[test]
fn moving_into_a_compact_block_keeps_doc_comment_ownership_on_the_next_move() {
    let original = "@fret(1)\ncomponent Dialog() {\n    box &panel {\n        /// moved docs\n        box &first {}\n        box &second {}\n    }\n    box &dest { box &anchor {} }\n}\n";
    let dest = target(PatchRole::Node, &["&dest"]);
    let anchor = target(PatchRole::Node, &["&dest", "&anchor"]);
    let moved = target(PatchRole::Node, &["&dest", "&first"]);
    let (draft, _) = apply(
        original,
        vec![PatchOp::Move {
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
    let formatted = fret_tooling::format_source(&draft).unwrap();
    assert!(
        formatted.contains("\n        /// moved docs\n        box &first"),
        "{formatted}"
    );
    let (returned, _) = apply(
        &formatted,
        vec![PatchOp::Move {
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
        let operation = PatchOp::Replace {
            target: item("&first"),
            expect: role_expect("&first"),
            replacement: replacement.into(),
        };
        assert!(
            matches!(plan_patch(&original, &batch(&original, vec![operation]), None), Err(PatchError::Conflict(message)) if message.contains("outer comments"))
        );
    }
}

#[test]
fn positional_replacements_use_the_leaf_tag_and_the_original_argument_index() {
    let source = "@fret(1)\nexport component Dialog() { text &caption(\"Before\", w: 80dp) }\n";
    let parsed = parse(source);
    let actuals = parsed
        .root()
        .descendants()
        .filter(|node| node.kind() == SyntaxKind::Actual)
        .collect::<Vec<_>>();
    let target = at_path(source, PatchRole::Actual, SyntaxKind::Actual);
    let replace = |target, node| PatchOp::Replace {
        target,
        expect: PatchNodeExpect {
            kind: PatchRole::Actual,
            digest: patch_declaration_digest(node),
        },
        replacement: "\"After\"".into(),
    };
    let (draft, _) = apply(source, vec![replace(target.clone(), &actuals[0])]);
    assert_eq!(draft, source.replace("Before", "After"));
    let mut second = target;
    *second.path.as_mut().unwrap().last_mut().unwrap() += 1;
    let snapshot = snapshot(source);
    assert!(matches!(
        plan_patch(
            &snapshot,
            &batch(&snapshot, vec![replace(second, &actuals[1])]),
            None
        ),
        Err(PatchError::Conflict(_))
    ));
}

#[test]
fn structural_replacements_preserve_unchanged_runs_and_reject_duplicate_slots() {
    let before = BASE.replace(
        "box &third {}",
        "box &third(w: 12px, opacity: 0.2, h: 24px)",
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
    let replace = |replacement: &str| PatchOp::Replace {
        target: item("&third"),
        expect: digest.clone(),
        replacement: replacement.into(),
    };
    let (after, edits) = apply(
        &before,
        vec![replace("box &third(w: 18px, opacity: 0.2, h: 26px)")],
    );
    assert_eq!(
        after,
        before
            .replace("w: 12px", "w: 18px")
            .replace("h: 24px", "h: 26px")
    );
    assert_eq!(edits.len(), 2);
    assert!(edits.iter().all(|edit| edit.end - edit.start == 1));

    let snapshot = snapshot(&before);
    let invalid = batch(
        &snapshot,
        vec![replace("box &third(w: 18px, opacity: 0.2, w: 26px)")],
    );
    assert!(matches!(
        plan_patch(&snapshot, &invalid, None),
        Err(PatchError::Conflict(_))
    ));
}

#[test]
fn structural_replacements_keep_crlf_boundaries_addressable() {
    let lf = "box &third(\n            w: 12px,\n        )";
    let crlf = lf.replace('\n', "\r\n");
    for (old, new) in [(lf, crlf.as_str()), (crlf.as_str(), lf)] {
        let before = BASE.replace("box &third {}", old);
        let parsed = parse(&before);
        let node = parsed
            .root()
            .descendants()
            .find(|node| node.kind() == SyntaxKind::Node && node.text().starts_with("box &third"))
            .unwrap();
        let (after, edits) = apply(
            &before,
            vec![PatchOp::Replace {
                target: item("&third"),
                expect: PatchNodeExpect {
                    kind: PatchRole::Node,
                    digest: patch_declaration_digest(&node),
                },
                replacement: new.into(),
            }],
        );
        assert_eq!(after, before.replace(old, new));
        assert_eq!(edits.len(), 2);
        for edit in edits {
            assert!(matches!(&before[edit.start..edit.end], "\n" | "\r\n"));
            assert!(matches!(edit.replacement.as_str(), "\n" | "\r\n"));
        }
    }
}

#[test]
fn checked_patch_runs_real_fret_data_compiler() {
    use fret_tooling::patch::plan_patch_checked;

    let doc = r#"@fret(1)
export component Dialog() {
    row &panel(w: 120px)
}
"#;
    let snap = snapshot(doc);
    let valid_batch = batch(
        &snap,
        vec![PatchOp::SetProperty {
            target: panel(),
            slot: PatchPropertySlot::Actual {
                property: "w".into(),
            },
            expect: present("w: 120px", Some(BindingMode::Fixed)),
            replacement: "w: 240px".into(),
        }],
    );
    let plan = plan_patch_checked(&snap, &valid_batch, &[]).expect("valid compile check");
    assert!(plan.approval.is_some());
    assert!(plan.drafts[&snap.entry].text().contains("w: 240px"));

    let invalid_batch = batch(
        &snap,
        vec![PatchOp::SetProperty {
            target: panel(),
            slot: PatchPropertySlot::Actual {
                property: "w".into(),
            },
            expect: present("w: 120px", Some(BindingMode::Fixed)),
            replacement: "w: $Unknown.missing".into(),
        }],
    );
    assert!(matches!(
        plan_patch_checked(&snap, &invalid_batch, &[]),
        Err(PatchError::Conflict(_))
    ));
}
use std::collections::BTreeMap;
