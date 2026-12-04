use std::fmt::Write;

use fret_core::{PseudoState, UiTree};
use fret_data::{
    BlueprintDraft, DataStore, MountId, SandboxLimit, SandboxPolicy, ValidationKind,
    parse_blueprint,
};

#[test]
fn cascade_visits_each_rule_once_per_node() {
    let source = r#"
@fret(1)
style (.left, .right, .left:hover) { opacity: 0.5 }
style (.right) { opacity: 0.7 }
template Main {
    box { class: "left right" }
    box { class: "right" }
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let [both, right] = tree.children(mount.root()).try_into().unwrap();
    for (hovered, expected) in [(false, 0.7), (true, 0.5), (false, 0.7)] {
        tree.set_pseudo_state(both, PseudoState::HOVERED, hovered);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.style(both).unwrap().opacity, expected);
        assert_eq!(tree.style(right).unwrap().opacity, 0.7);
        let trace = mount.cascade_trace(&tree, &store, both);
        let opacity = trace
            .iter()
            .find(|entry| entry.property == "opacity")
            .unwrap();
        assert_eq!(opacity.declarations.len(), 2);
    }
}

#[test]
fn forwarded_memberships_with_the_same_name_share_one_bucket_visit() {
    let source = r#"
@fret(1)
style (Leaf::part(title)) { opacity: 0.5 }
template Leaf {
    box @part(title) export @part(title) { key: "title" }
}
template Middle { Leaf export @part(title = title); }
template Main { Middle; }
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let title = tree.find_by_key(mount.root(), "title").unwrap();
    let trace = mount.cascade_trace(&tree, &store, title);
    let opacity = trace
        .iter()
        .find(|entry| entry.property == "opacity")
        .unwrap();
    assert_eq!(opacity.declarations.len(), 1);
}

fn bucket_source(in_bucket: usize, other_buckets: usize) -> String {
    let mut source = String::from("@fret(1)\ntemplate Main { box { class: \"target\" } }\n");
    for _ in 0..in_bucket {
        writeln!(source, "style (.target, .target:hover) {{ opacity: 0.5 }}").unwrap();
    }
    for index in 0..other_buckets {
        writeln!(source, "style (.other-{index}) {{ opacity: 0.8 }}").unwrap();
    }
    source
}

#[test]
fn native_bucket_admission_counts_candidates_in_each_bucket() {
    let namespace = MountId("mod.cascade".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_style_rules = 512;

    for (limit, count, admitted) in [(2, 2, true), (2, 3, false), (0, 1, false)] {
        policy.limits.max_rules_per_bucket = limit;
        let source = bucket_source(count, 2);
        let draft = BlueprintDraft::new(parse_blueprint(&source).unwrap());
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let result = draft.mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        );
        if admitted {
            let mount = result.unwrap();
            let [target] = tree.children(mount.root()).try_into().unwrap();
            assert_eq!(tree.style(target).unwrap().opacity, 0.5);
        } else {
            let Err(errors) = result else {
                panic!("admitted {count} rules with a bucket limit of {limit}");
            };
            let [error] = errors.as_slice() else {
                panic!("expected one admission error, got {errors:?}");
            };
            assert_eq!(
                error.kind,
                ValidationKind::Limit(SandboxLimit::RulesPerBucket)
            );
            assert_eq!(error.span.start, source.rfind("style (.target").unwrap());
            assert_eq!(tree.len(), 0);
        }
    }
}

#[test]
fn linking_checks_inactive_theme_buckets_and_nested_declaration_runs() {
    let source = r#"
@fret(1)
theme alternate {
    style (.target) {
        opacity: 0.2
        :hover { opacity: 0.7 }
        opacity: 0.5
    }
}
template Main { box }
"#;
    let namespace = MountId("mod.cascade".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_rules_per_bucket = 2;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let Err(errors) = draft.mount(&mut tree, &mut store, "Main", Some(namespace), &policy) else {
        panic!("admitted a theme with three declaration runs in one bucket");
    };
    let [error] = errors.as_slice() else {
        panic!("expected one admission error, got {errors:?}");
    };
    assert_eq!(
        error.kind,
        ValidationKind::Limit(SandboxLimit::RulesPerBucket)
    );
    assert_eq!(error.span.start, source.rfind("opacity: 0.5").unwrap());
    assert_eq!(tree.len(), 0);
}

#[test]
fn visual_subscriber_admission_counts_live_edges_per_keyed_scope() {
    let namespace = MountId("mod.visual".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    let source = r#"
@fret(1)
extern rows: List<Int>
extern extra: Bool
template Main {
    for row in (rows) key (row.self) {
        box {
            box &source
            box &first @visual-from(&source, open, hover)
            if (extra) { box &second @visual-from(&source, open) }
        }
    }
}
"#;
    policy.allow_read("rows").allow_read("extra");
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    for (limit, extra, admitted) in [(1, false, true), (1, true, false), (0, false, false)] {
        policy.limits.max_visual_subscribers = limit;
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let rows = store.path("rows");
        let enabled = store.path("extra");
        assert!(store.set(rows, vec![1_i64.into(), 2_i64.into()].into()));
        assert!(store.set(enabled, extra.into()));
        let result = draft.mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        );
        if admitted {
            let mut mount = result.unwrap();
            let [first_row, second_row] = tree.children(mount.root()).try_into().unwrap();
            let [source, target] = tree.children(first_row).try_into().unwrap();
            let other_target = tree.children(second_row)[1];
            tree.set_pseudo_state(source, PseudoState::OPEN, true);
            assert_eq!(tree.state_attr(target, "data-visual-open"), Some("true"));
            assert_eq!(tree.state_attr(other_target, "data-visual-open"), None);
            assert!(store.set(enabled, true.into()));
            let result = mount.flush(&mut tree, &mut store);
            assert!(result.is_err(), "admitted an additional live subscriber");
            assert_eq!(tree.children(first_row), &[source, target]);
            assert_eq!(tree.state_attr(target, "data-visual-open"), Some("true"));
        } else {
            let Err(errors) = result else {
                panic!("admitted a source over its limit of {limit}");
            };
            let [error] = errors.as_slice() else {
                panic!("expected one admission error, got {errors:?}");
            };
            assert_eq!(
                error.kind,
                ValidationKind::Limit(SandboxLimit::VisualSubscribers)
            );
            let target = if extra { "&second" } else { "&first" };
            assert!(source[error.span.start..][..error.span.len].contains(target));
            assert_eq!(tree.len(), 0);
        }
    }
}
