use std::{collections::BTreeMap, num::NonZeroU32};

use fret_core::UiTree;
use fret_data::{
    BlueprintDraft, DataStore, GpuSurfaceBounds, MountId, SandboxPolicy, UiBlueprint,
    asset::{AssetBytes, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
};
use fret_syntax::{SyntaxKind as K, SyntaxNode};
use fret_tooling::{
    Source,
    patch::{
        CascadeTier, PatchBatch, PatchBefore, PatchError, PatchNeighbors, PatchNodeExpect, PatchOp,
        PatchPreview, PatchRole, PatchSnapshot, PatchTarget, ReloadDecision, ReloadResetReason,
        patch_declaration_digest, plan_patch, preview_patch_impact,
    },
};

const URI: &str = "main.fret";

fn setup(source: &str) -> PatchSnapshot {
    PatchSnapshot {
        entry: URI.into(),
        sources: [(URI.into(), Source::new(URI, source))].into(),
        ..Default::default()
    }
}

fn load(source: &str) -> UiBlueprint {
    let roots = PackageRoots::new();
    let entry = roots.resolve(URI).unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    // Preview and the baseline loader can assign different provider revisions to identical bytes.
    provider.insert(URI, AssetBytes::Static(b"")).unwrap();
    provider
        .insert(URI, AssetBytes::Shared(source.as_bytes().into()))
        .unwrap();
    match load_blueprint(&mut provider, &entry).unwrap() {
        LoadOutcome::Ready(blueprint) => blueprint,
        LoadOutcome::Pending { .. } => panic!("inline fixture must load immediately"),
    }
}

fn target(node: &SyntaxNode, kind: PatchRole, owner: &str) -> PatchTarget {
    let mut path = Vec::new();
    let mut current = node.clone();
    while let Some(parent) = current.parent() {
        path.push(
            parent
                .children()
                .position(|child| {
                    child.range() == current.range() && child.kind() == current.kind()
                })
                .unwrap(),
        );
        current = parent.clone();
    }
    path.reverse();
    PatchTarget {
        document: URI.into(),
        owner: owner.into(),
        kind,
        path: Some(path),
        site: Vec::new(),
        style: None,
        projection: None,
        edit_scope: None,
        batch_handle: None,
    }
}

fn replace(node: &SyntaxNode, kind: PatchRole, owner: &str, replacement: &str) -> PatchOp {
    PatchOp::Replace {
        target: target(node, kind, owner),
        expect: PatchNodeExpect {
            kind,
            digest: patch_declaration_digest(node),
        },
        replacement: replacement.into(),
    }
}

#[test]
fn inline_insert_and_move_validate_comma_list_neighbors() {
    let source = r#"@fret(1)
template Main {
    rich_text(t("hint", inline: { first: input_prompt(use_key), last: input_prompt(other_key) }))
}
"#;
    let snapshot = setup(source);
    let root = fret_syntax::parse(source).root();
    let list = root
        .descendants()
        .find(|node| node.kind() == K::RecordExpr)
        .unwrap();
    let mut entries = list.children().filter(|node| node.kind() == K::RecordField);
    let first = target(&entries.next().unwrap(), PatchRole::RichTextInline, "Main");
    let last = target(&entries.next().unwrap(), PatchRole::RichTextInline, "Main");
    let list = target(&list, PatchRole::RichTextInlineList, "Main");
    let plan = |op| plan_patch(&snapshot, &batch(&snapshot, vec![op]), None);
    let insert = |previous| PatchOp::InsertBefore {
        expect: Box::new(PatchBefore {
            parent: list.clone(),
            anchor: last.clone(),
            previous,
        }),
        replacement: "middle: input_prompt(third_key)".into(),
        handle: None,
    };
    assert!(plan(insert(None)).is_err());
    assert!(plan(insert(Some(first.clone()))).unwrap().drafts[URI].text().contains(
        "first: input_prompt(use_key), middle: input_prompt(third_key), last: input_prompt(other_key)"
    ));
    let moved = plan(PatchOp::Move {
        target: last,
        expect: Box::new(PatchNeighbors {
            parent: list.clone(),
            previous: Some(first.clone()),
            next: None,
        }),
        destination: Box::new(PatchBefore {
            parent: list,
            anchor: first,
            previous: None,
        }),
    })
    .unwrap();
    assert!(
        moved.drafts[URI]
            .text()
            .contains("last: input_prompt(other_key), first: input_prompt(use_key),")
    );
}

#[test]
fn moves_inline_entries_across_lists_with_trailing_comments_and_arg_constraints() {
    let source = r#"@fret(1)
template Main {
    rich_text(t("hint", inline: {
        /// Prompt shown for the primary key.
        prompt: input_prompt(use_key), // Move me with the prompt.
        other: "literal",
    }))
    rich_text(t("second", args: {
        label: "Label",
    }))
}
"#;
    let snapshot = setup(source);
    let root = fret_syntax::parse(source).root();
    let mut lists = root
        .descendants()
        .filter(|node| node.kind() == K::RecordExpr);
    let inline = lists.next().unwrap();
    let args = lists.next().unwrap();
    let mut entries = inline
        .children()
        .filter(|node| node.kind() == K::RecordField);
    let prompt = target(&entries.next().unwrap(), PatchRole::RichTextInline, "Main");
    let other = target(&entries.next().unwrap(), PatchRole::RichTextInline, "Main");
    let label = target(
        &args
            .children()
            .find(|node| node.kind() == K::RecordField)
            .unwrap(),
        PatchRole::RecordField,
        "Main",
    );
    let inline = target(&inline, PatchRole::RichTextInlineList, "Main");
    let destination = Box::new(PatchBefore {
        parent: target(&args, PatchRole::RichTextInlineList, "Main"),
        anchor: label,
        previous: None,
    });
    let plan = |op| plan_patch(&snapshot, &batch(&snapshot, vec![op]), None);
    assert!(
        plan(PatchOp::InsertBefore {
            expect: destination.clone(),
            replacement: "text: \"literal\"".into(),
            handle: None,
        })
        .is_err()
    );
    let inserted = plan(PatchOp::InsertBefore {
        expect: destination.clone(),
        replacement: "extra: input_prompt(other_key) // Inserted prompt.".into(),
        handle: None,
    })
    .unwrap();
    assert!(
        inserted.drafts[URI]
            .text()
            .contains("extra: input_prompt(other_key), // Inserted prompt.\n        label:")
    );
    assert!(
        plan(PatchOp::Move {
            target: other.clone(),
            expect: Box::new(PatchNeighbors {
                parent: inline.clone(),
                previous: Some(prompt.clone()),
                next: None
            }),
            destination: destination.clone(),
        })
        .is_err()
    );
    let moved = plan(PatchOp::Move {
        target: prompt,
        expect: Box::new(PatchNeighbors {
            parent: inline,
            previous: None,
            next: Some(other),
        }),
        destination,
    })
    .unwrap();
    let text = moved.drafts[URI].text();
    let (inline, args) = text.split_once("args:").unwrap();
    assert!(inline.contains("other: \"literal\","));
    assert!(!inline.contains("Move me"));
    assert!(
        args.contains(concat!(
            "/// Prompt shown for the primary key.\n        ",
            "prompt: input_prompt(use_key), // Move me with the prompt.\n        label:"
        )),
        "{text}"
    );
}

fn batch(snapshot: &PatchSnapshot, ops: Vec<PatchOp>) -> PatchBatch {
    PatchBatch {
        protocol: 2,
        baseline: snapshot.baseline(),
        ops,
    }
}

#[test]
fn structural_roles_address_nominal_types_motion_style_facts_and_inline_objects() {
    let source = r#"@fret(1)
export enum Mode { Idle, Run(u64) }
export struct Row { id: u64 }
@style-facts { active: Bool }
template Main {
    choreography phase (mode) { from Idle -> Run { handoff: wait-exit } }
    box @fact(active, true)
    rich_text(t("hint", inline: { key: input_prompt(use_key) }))
}
"#;
    let snapshot = setup(source);
    let parse = fret_syntax::parse(source);
    assert!(parse.is_ok(), "{:?}", parse.diagnostics());
    let root = parse.root();
    for (syntax, role, owner, from, replacement) in [
        (
            K::Enum,
            PatchRole::EnumDecl,
            "Mode",
            "export enum",
            "export enum Mode { Idle, Run(u64), End }",
        ),
        (
            K::Struct,
            PatchRole::RecordDecl,
            "Row",
            "export struct",
            "export struct Row { id: u64; label: String? }",
        ),
        (
            K::Choreo,
            PatchRole::Choreography,
            "Main",
            "choreography",
            "choreography phase (mode) { from * -> Idle {} }",
        ),
        (
            K::Edge,
            PatchRole::TransitionEdge,
            "Main",
            "from Idle",
            "from * -> Idle {}",
        ),
        (
            K::StandaloneBlock,
            PatchRole::StyleFacts,
            "$module",
            "@style-facts",
            "@style-facts { active: Bool; level: Int }",
        ),
        (
            K::StyleFact,
            PatchRole::Fact,
            "$module",
            "active:",
            "level: Int",
        ),
        (
            K::DirectiveAttachment,
            PatchRole::Fact,
            "Main",
            "@fact",
            "@fact(active, false)",
        ),
        (
            K::RecordField,
            PatchRole::RichTextInline,
            "Main",
            "key:",
            "key: input_prompt(other_key)",
        ),
    ] {
        let node = root
            .descendants()
            .find(|node| node.kind() == syntax && node.text().trim_start().starts_with(from))
            .unwrap();
        let plan = plan_patch(
            &snapshot,
            &batch(&snapshot, vec![replace(&node, role, owner, replacement)]),
            None,
        )
        .unwrap_or_else(|error| panic!("{role:?}: {error}"));
        assert!(plan.drafts[URI].text().contains(replacement), "{role:?}");
    }
    let argument = root
        .descendants()
        .find(|node| {
            node.kind() == K::RecordField && node.text().trim_start().starts_with("inline:")
        })
        .unwrap();
    let op = replace(
        &argument,
        PatchRole::RichTextInline,
        "Main",
        "key: input_prompt(other_key)",
    );
    assert!(plan_patch(&snapshot, &batch(&snapshot, vec![op]), None).is_err());
}

#[test]
fn preview_preserves_a_named_descendant_when_anonymous_siblings_shift() {
    let source =
        "@fret(1)\ntemplate Main { box { box { text_input &editor { key: \"editor\" } } } }\n";
    let snapshot = setup(source);
    let parsed = fret_syntax::parse(source);
    let template = parsed
        .root()
        .children()
        .find(|node| node.kind() == K::Template)
        .unwrap();
    let op = replace(
        &template,
        PatchRole::Template,
        "Main",
        "template Main { box { box {}; box { text_input &editor { key: \"editor\" } } } }",
    );
    let plan = plan_patch(&snapshot, &batch(&snapshot, vec![op]), None).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = load(source)
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
    let container = tree.parent(editor).unwrap();
    let report = preview_patch_impact(
        &snapshot,
        &plan,
        PatchPreview { tree, store, mount },
        |_| Ok(BTreeMap::new()),
    )
    .unwrap();
    let survivor = report
        .survivors
        .iter()
        .find(|entry| entry.previous == editor)
        .unwrap();
    assert_eq!(survivor.decision, ReloadDecision::Preserve);
    assert_eq!(survivor.resources.editor, ReloadDecision::Preserve);
    assert_eq!(survivor.current, Some(editor));
    let container = report
        .survivors
        .iter()
        .find(|entry| entry.previous == container)
        .unwrap();
    assert_eq!(
        container.decision,
        ReloadDecision::Reset(ReloadResetReason::ContainerShift)
    );
    assert!(!report.entering.is_empty());
}

#[test]
fn preview_rejects_a_mount_with_different_bytes_at_the_same_uri() {
    let snapshot = setup("@fret(1)\ntemplate Main { box }\n");
    let plan = plan_patch(&snapshot, &batch(&snapshot, Vec::new()), None).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = load("@fret(1)\ntemplate Main { box }\n// separate revision\n")
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let result = preview_patch_impact(
        &snapshot,
        &plan,
        PatchPreview { tree, store, mount },
        |_| panic!("ABI projection must not run on a stale mount"),
    );
    assert!(matches!(result, Err(PatchError::Stale)));
}

#[test]
fn preview_reports_owner_boundary_reset_and_cascade_abi_and_gpu_changes() {
    let source = r#"@fret(1)
style (text_input) { opacity: 0.75 }
template Main {
    scroll_view { text_input &editor { key: "editor" } }
    box &obsolete { key: "obsolete" }
}
template Helper { box }
"#;
    let snapshot = setup(source);
    let parsed = fret_syntax::parse(source);
    let root = parsed.root();
    let template = root
        .children()
        .find(|node| node.kind() == K::Template)
        .unwrap();
    let style = root
        .children()
        .find(|node| node.kind() == K::SharedStyle)
        .unwrap();
    let plan = plan_patch(&snapshot, &batch(&snapshot, vec![
        replace(&template, PatchRole::Template, "Main", "export template Main { scroll_view { isolate-layer: true; text_input &editor { key: \"editor\" } }; Helper }"),
        replace(&style, PatchRole::SharedStyle, "$module", "style (text_input:not(:disabled)) { opacity: 0.5 }"),
    ]), None).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let namespace = MountId("mod.preview".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_asset(URI);
    policy.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [100, 100],
        max_scale: 1.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    });
    let mount = BlueprintDraft::new(load(source))
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
    let obsolete = tree.find_by_key(mount.root(), "obsolete").unwrap();
    let report = preview_patch_impact(
        &snapshot,
        &plan,
        PatchPreview { tree, store, mount },
        |module| {
            let manifest = module.manifest("Main").map_err(|error| error.to_string())?;
            Ok(manifest
                .templates
                .into_iter()
                .map(|entry| (entry.name.to_string(), "template".into()))
                .collect())
        },
    )
    .unwrap();
    let survivor = report
        .survivors
        .iter()
        .find(|entry| entry.previous == editor)
        .unwrap();
    assert_eq!(
        survivor.decision,
        ReloadDecision::Reset(ReloadResetReason::OwnerBoundaryReset)
    );
    assert_eq!(
        survivor.resources.ime,
        ReloadDecision::Reset(ReloadResetReason::OwnerBoundaryReset)
    );
    let removed = report
        .survivors
        .iter()
        .find(|entry| entry.previous == obsolete)
        .unwrap();
    assert_eq!(removed.decision, ReloadDecision::Remove);
    assert_eq!(removed.current, None);
    let json = serde_json::to_value(&report).unwrap();
    let removed_wire = json["survivors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["decision"] == "remove")
        .unwrap();
    assert!(removed_wire["current_site"].is_null());
    assert!(removed_wire["site"]["start"].is_u64());
    assert!(json["survivors"].as_array().unwrap().iter().any(|entry| {
        entry["resources"]["ime"] == serde_json::json!({"reset": "owner_boundary_reset"})
            && entry["current_site"]["start"].is_u64()
    }));
    assert_eq!(json["gpu_quota"]["after"]["isolated_layers"], 1);
    let cascade = report
        .cascade
        .iter()
        .find(|entry| entry.node == editor && entry.property == "opacity")
        .unwrap();
    let old = cascade.change.before.as_ref().unwrap();
    let new = cascade.change.after.as_ref().unwrap();
    let old_winner = &old.declarations[old.winner.unwrap()];
    let new_winner = &new.declarations[new.winner.unwrap()];
    assert_ne!(old_winner.source_digest, new_winner.source_digest);
    assert_eq!(old_winner.tier, Some(CascadeTier::Base));
    assert_eq!(new_winner.tier, Some(CascadeTier::Refined));
    let abi = report
        .bindgen_abi
        .iter()
        .find(|entry| entry.symbol == "Helper")
        .unwrap();
    assert_eq!(abi.change.before, None);
    assert_eq!(abi.change.after.as_deref(), Some("template"));
    let gpu = report.gpu_quota.unwrap();
    assert_eq!(
        (gpu.before.isolated_layers, gpu.after.isolated_layers),
        (0, 1)
    );
    assert!(gpu.after.offscreen_samples > gpu.before.offscreen_samples);
}
