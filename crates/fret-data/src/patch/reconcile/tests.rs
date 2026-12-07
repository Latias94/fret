use super::*;

use crate::parse_blueprint;
use crate::patch::*;
use fret_core::{ChangeSource, EditMode, UiAction};

fn tracked(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            tree,
            store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap()
}

#[test]
fn diamond_publication_is_atomic_in_both_mount_orders() {
    use crate::frame::PublishedBatch;
    use fret_core::{FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Observer(Mutex<Vec<FrameDiagnosticRecord>>);
    impl FrameDiagnosticSink for Observer {
        fn on_stage_boundary(
            &self,
            _: TreeId,
            _: u64,
            _: FrameStage,
            records: &[FrameDiagnosticRecord],
        ) {
            self.0.lock().unwrap().extend_from_slice(records);
        }
    }

    for reverse in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let host = store.path("external");
        let rows = store.path("rows");
        assert!(store.set(host, 0_i64.into()));
        assert!(store.set(rows, vec![1_i64.into(), 1_i64.into()].into()));
        let mut source = tracked(
            r#"@fret(1)
            state count: Int = 0
            extern external: Int
            template Main {
                button { key: "step"; value: count; on click => { set count = count + 1; emit write_intent(external, count); } }
                if (count >= 2) { text { key: "staged"; value: "added"; } }
            }"#,
            &mut tree,
            &mut store,
        );
        let button = tree.find_by_key(source.root(), "step").unwrap();
        let count = source.module_local_path(&store, button, "count").unwrap();
        let [left, right, sum] = ["left", "right", "sum"].map(|name| store.path(name));
        let compile = |text, inputs: &[(&str, PathId)]| {
            crate::expr::CompiledExpr::compile_expr(text, |path| {
                inputs
                    .iter()
                    .find_map(|&(name, id)| (name == path).then_some(id))
                    .unwrap()
            })
            .unwrap()
        };
        store
            .replace_computed([
                (
                    sum,
                    Some(compile("left + right", &[("left", left), ("right", right)])),
                ),
                (right, Some(compile("count * 4", &[("count", count)]))),
                (left, Some(compile("count + 2", &[("count", count)]))),
            ])
            .unwrap();
        let mut a = tracked(
            "@fret(1)\ntemplate Main { text { key: \"left\"; value: left; } }",
            &mut tree,
            &mut store,
        );
        let mut b = tracked(
            "@fret(1)\ntemplate Main { text { key: \"right\"; value: right; } }",
            &mut tree,
            &mut store,
        );
        let mut consumer = tracked(
            r#"@fret(1)
            template Main {
                text { key: "sum"; value: sum; }
                if (sum >= 12) { for row in (rows) key (row.self) { text { value: row; } } }
            }"#,
            &mut tree,
            &mut store,
        );
        let observer = Arc::new(Observer::default());
        tree.set_diagnostic_sink(Some(observer.clone()));
        for mount in [&source, &a, &b, &consumer] {
            mount.take_delta(&mut store);
        }
        let publish =
            |tree: &mut UiTree, store: &mut DataStore, mut mounts: [&mut MountedBlueprint; 4]| {
                if reverse {
                    mounts.reverse();
                }
                store.publish_frame(tree, mounts)
            };
        let mut host_calls = 0;
        let mut undo = Vec::new();
        let mut deliver =
            |batch: PublishedBatch, tree: &mut UiTree, store: &mut DataStore, reenter| {
                assert_eq!(
                    batch.stage(),
                    crate::PublicationStage::PostPublishHostEffects
                );
                assert_eq!(store.publication_stage(), None);
                for action in batch.into_actions() {
                    let UiAction::SetPath {
                        path,
                        mode: EditMode::Absolute(value),
                        tx,
                        ..
                    } = action
                    else {
                        panic!("expected host write intent")
                    };
                    assert_eq!(path, host);
                    undo.push(tx);
                    host_calls += 1;
                    assert!(store.set(path, value));
                }
                if reenter {
                    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
                }
            };
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
        let batch = publish(
            &mut tree,
            &mut store,
            [&mut source, &mut a, &mut b, &mut consumer],
        )
        .unwrap();
        let first = batch.id;
        assert_eq!(
            [left, right, sum].map(|path| store.get(path).unwrap().as_i64().unwrap()),
            [3, 4, 7]
        );
        assert_eq!(store.get(host), Some(&UiValue::I64(0)));
        deliver(batch, &mut tree, &mut store, true);

        let revision = store.value_revision();
        let incomplete = store
            .publish_frame(&mut tree, [&mut source, &mut a, &mut b])
            .unwrap_err();
        assert!(
            incomplete
                .to_string()
                .contains("must participate in publication")
        );
        assert_eq!(store.value_revision(), revision);
        assert_eq!(store.get(sum), Some(&UiValue::I64(7)));
        let rejected = publish(
            &mut tree,
            &mut store,
            [&mut source, &mut a, &mut b, &mut consumer],
        )
        .unwrap_err();
        assert!(
            rejected.to_string().contains("duplicate row key"),
            "{rejected}"
        );
        assert_eq!(store.publication_stage(), None);
        assert_eq!(store.value_revision(), revision);
        assert_eq!(store.get(count), Some(&UiValue::I64(1)));
        assert_eq!(store.get(sum), Some(&UiValue::I64(7)));
        assert_eq!(store.get(host), Some(&UiValue::I64(1)));
        assert_eq!(tree.kind(button), Some(&NodeKind::Text("1".into())));
        assert!(tree.pending_actions().is_empty());

        assert!(store.set(rows, vec![1_i64.into(), 2_i64.into()].into()));
        let next = publish(
            &mut tree,
            &mut store,
            [&mut source, &mut a, &mut b, &mut consumer],
        )
        .unwrap();
        assert_ne!(first, next.id);
        assert_eq!(store.get(sum), Some(&UiValue::I64(12)));
        deliver(next, &mut tree, &mut store, false);
        assert_eq!((host_calls, undo.len()), (2, 2));
        let added = tree.find_by_key(source.root(), "staged").unwrap();
        assert!(source.take_delta(&mut store).spawned.contains(&added));
        let sum_node = tree.find_by_key(consumer.root(), "sum").unwrap();
        assert_eq!(tree.kind(sum_node), Some(&NodeKind::Text("12".into())));
        tree.flush_diagnostics(1, FrameStage::Publication);
        let records = observer.0.lock().unwrap();
        assert!(matches!(
            records.as_slice(),
            [
                FrameDiagnosticRecord::PublicationBatch {
                    committed: true,
                    rejected_mounts: 0,
                    ..
                },
                FrameDiagnosticRecord::PublicationBatch {
                    committed: false,
                    rejected_mounts: 1,
                    ..
                },
                FrameDiagnosticRecord::PublicationBatch {
                    committed: false,
                    rejected_mounts: 1,
                    ..
                },
                FrameDiagnosticRecord::PublicationBatch {
                    committed: true,
                    rejected_mounts: 0,
                    ..
                },
            ]
        ));
    }
}

#[test]
fn panicking_observer_leaves_the_committed_batch_reusable() {
    use fret_core::{
        DirtyFlags,
        observe::{CoreFrameStats, InvalidationCause, UiObserver},
    };
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct Observer;
    impl UiObserver for Observer {
        fn on_frame(&self, _: CoreFrameStats) {}
        fn on_invalidation(&self, _: NodeId, _: DirtyFlags, _: InvalidationCause) {
            panic!("observer panic");
        }
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.path("show");
    assert!(store.set(show, false.into()));
    let mut mount = tracked(
        "@fret(1)\ntemplate Main { if (show) { box { key: \"child\" } } }",
        &mut tree,
        &mut store,
    );
    tree.set_observer(Some(Arc::new(Observer)));
    assert!(store.set(show, true.into()));
    assert!(
        catch_unwind(AssertUnwindSafe(
            || store.publish_frame(&mut tree, [&mut mount])
        ))
        .is_err()
    );
    assert_eq!(store.publication_stage(), None);
    assert!(tree.find_by_key(mount.root(), "child").is_some());
    tree.set_observer(None);
    assert!(store.set(show, false.into()));
    store.flush_mounts(&mut tree, [&mut mount]).unwrap();
    assert!(tree.find_by_key(mount.root(), "child").is_none());
}

#[test]
fn panicking_localizer_rolls_back_the_prepare_journal_and_preserves_the_input() {
    use crate::i18n::{L10nRequest, Localizer};
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct PanickingLocalizer;

    impl Localizer for PanickingLocalizer {
        fn revision(&self) -> u64 {
            panic!("localizer panic");
        }

        fn locale(&self) -> &str {
            "en"
        }

        fn direction(&self) -> fret_core::layout::Direction {
            fret_core::layout::Direction::Ltr
        }

        fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
            false
        }
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = tracked(
        r#"@fret(1)
        state count: Int = 0
        template Main { box { key: "button"; on click => set count = count + 1 } }"#,
        &mut tree,
        &mut store,
    );
    let button = tree.find_by_key(mount.root(), "button").unwrap();
    let count = mount.module_local_path(&store, button, "count").unwrap();
    assert!(tree.trigger(
        button,
        &fret_core::EventKind::Click,
        fret_core::ChangeSource::Mouse
    ));
    let revision = store.value_revision();
    store.set_localizer(Some(Box::new(PanickingLocalizer)));

    assert!(
        catch_unwind(AssertUnwindSafe(
            || store.publish_frame(&mut tree, [&mut mount])
        ))
        .is_err()
    );
    assert_eq!(store.publication_stage(), None);
    assert_eq!(store.value_revision(), revision);
    assert_eq!(store.get(count), Some(&UiValue::I64(0)));

    store.set_localizer(None);
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(store.get(count), Some(&UiValue::I64(1)));
    mount.unmount(&mut tree, &mut store);
    assert_eq!(store.get(count), None);
}

#[test]
fn an_externally_removed_root_retires_only_its_mount() {
    for presence_flush in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let input = store.path("input");
        assert!(store.set(input, 1_i64.into()));
        let mut lost = tracked(
            r#"@fret(1)
            state saved: String = "draft"
            template Main { text_input { key: "editor"; value <=> saved; } }
            "#,
            &mut tree,
            &mut store,
        );
        let mut sibling = tracked(
            "@fret(1)\ntemplate Main { text { key: \"alive\"; value: input; } }",
            &mut tree,
            &mut store,
        );
        let editor = tree.find_by_key(lost.root(), "editor").unwrap();
        let alive = tree.find_by_key(sibling.root(), "alive").unwrap();
        let path = lost.write_binding(editor, "value").unwrap().path;
        lost.take_delta(&mut store);
        assert!(tree.remove_subtree(lost.root()));
        assert!(store.set(input, 2_i64.into()));
        if presence_flush {
            lost.flush_with_presence(&mut tree, &mut store, |_, _, _, _| {
                panic!("a retired mount has no presence changes")
            })
            .unwrap();
            assert_eq!(lost.root(), NodeId::default());
        }
        store
            .flush_mounts(&mut tree, [&mut lost, &mut sibling])
            .unwrap();
        assert!(lost.ensure_mounted(&store).is_err());
        assert_eq!(store.get(path), None);
        assert!(lost.take_delta(&mut store).removed.contains(&editor));
        assert_eq!(tree.kind(alive), Some(&NodeKind::Text("2".into())));
        assert!(store.set(input, 3_i64.into()));
        store.flush_mounts(&mut tree, [&mut sibling]).unwrap();
        assert_eq!(tree.kind(alive), Some(&NodeKind::Text("3".into())));
    }
}

#[test]
fn closing_controller_layer_keeps_its_paint_through_the_post_publish_callback() {
    use crate::schema::{ControlPortSpec, PartSpec, PortKind, PortPhase, PropSpec, PropType};
    use fret_core::behaviors::{Layer, LayerKind};

    const DIALOG: CustomTagSpec = CustomTagSpec::new("dialog", &[])
        .with_properties(&[PropSpec::new("open", PropType::Bool)])
        .with_parts(&[PartSpec::required("content")])
        .with_control_metadata(
            &[ControlPortSpec {
                name: "open",
                kind: PortKind::Bool,
                phase: PortPhase::Presence,
                default_prop: None,
                request_action: None,
            }],
            &[],
        );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    let payload = store.path("payload");
    assert!(store.set(shown, true.into()));
    assert!(store.set(payload, "before".into()));
    let mut mount = parse_blueprint(
        r#"@fret(1)
        template Main {
            dialog { key: "dialog"; open: shown;
                box @part(content) { key: "panel";
                    text { key: "message"; value: payload; }
                    if (shown) { text { key: "detail"; value: "Detail"; } }
                }
            }
        }"#,
    )
    .unwrap()
    .compile(&[DIALOG])
    .unwrap()
    .mount(&mut tree, &mut store, "Main", MountOptions::default())
    .unwrap();
    let dialog = tree.find_by_key(mount.root(), "dialog").unwrap();
    let panel = tree.find_by_key(dialog, "panel").unwrap();
    let message = tree.find_by_key(panel, "message").unwrap();
    let detail = tree.find_by_key(panel, "detail").unwrap();
    tree.open_layer(mount.root(), Layer::new(panel, LayerKind::Modal))
        .unwrap();
    tree.set_exit_transition(panel, true);
    assert!(store.set(shown, false.into()));
    assert!(store.set(payload, "".into()));
    let mut called = false;
    mount
        .flush_with_presence(&mut tree, &mut store, |tree, store, mount, changed| {
            called = true;
            assert_eq!(store.publication_stage(), None);
            assert_eq!(changed, [dialog]);
            assert_eq!(mount.presence_value(store, dialog), Some(&false.into()));
            assert_eq!(tree.kind(message), Some(&NodeKind::Text("before".into())));
            assert_eq!(tree.parent(detail), Some(panel));
            assert!(tree.retire_layer(panel));
        })
        .unwrap();
    assert!(called);
    assert!(tree.pseudo_state(panel).contains(PseudoState::EXITING));
}

#[test]
fn deep_mount_reload_rollback_and_drop_fit_a_debug_thread() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let depth = 60;
            let source = format!(
                "@fret(1)\ntemplate Main {{ {} text {{ key: \"deep\"; value: \"old\"; }} {} }}",
                "box {\n".repeat(depth),
                "}\n".repeat(depth)
            );
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mut mount = tracked(&source, &mut tree, &mut store);
            let leaf = tree.find_by_key(mount.root(), "deep").unwrap();
            mount.take_delta(&mut store);
            let reloaded = source.replace("\"old\"", "\"new\"");
            patch_blueprint(
                &mut tree,
                &mut store,
                &mut mount,
                parse_blueprint(&reloaded).unwrap(),
            )
            .unwrap();
            assert_eq!(tree.kind(leaf), Some(&NodeKind::Text("new".into())));

            let rows = store.path("rows");
            assert!(store.set(rows, vec![1_i64.into(), 1_i64.into()].into()));
            let mut rejected = reloaded;
            let end = rejected.rfind('}').unwrap();
            rejected.insert_str(
                end,
                "for row in (rows) key (row.self) { text { value: row; } }\n",
            );
            assert!(
                patch_blueprint(
                    &mut tree,
                    &mut store,
                    &mut mount,
                    parse_blueprint(&rejected).unwrap()
                )
                .is_err()
            );
            assert_eq!(tree.kind(leaf), Some(&NodeKind::Text("new".into())));
            assert!(mount.unmount(&mut tree, &mut store).removed.contains(&leaf));
            assert!(tree.kind(leaf).is_none());
            drop(mount);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn structural_rebuilds_reuse_the_link_index_without_retiring_nodes() {
    let source = parse_blueprint(
        r##"
        @fret(1)

        template Main {
            if (epoch >= 0) {
                text &caption {
                    value: "Caption"
                }
                button &target {
                    labelled-by: "#caption"
                }
            }
        }
    "##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let epoch = store.key::<i64>("epoch");
    assert!(store.set_typed(epoch, 0));
    let mut mount = source
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let [caption, target]: [NodeId; 2] = tree.children(mount.root()).try_into().unwrap();
    assert!(mount.links.is_some());
    let subscribers = tree.removal_subscriber_slots();
    assert!(subscribers > 0);
    mount.take_delta(&mut store);
    for next in 1..=512 {
        assert!(store.set_typed(epoch, next));
        assert!(store.mount_changes(mount.token).unwrap().structural_dirty);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.removal_subscriber_slots(), subscribers);
        assert_eq!(tree.children(mount.root()), [caption, target]);
        assert_eq!(
            tree.authored_semantics(target).unwrap().labelled_by,
            Some(caption)
        );
        let delta = mount.take_delta(&mut store);
        assert!(delta.spawned.is_empty() && delta.removed.is_empty());
    }
}

#[test]
fn forwarded_lexical_semantic_refs_follow_target_scope_and_lifetime() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show_hint = store.key::<bool>("show_hint");
    assert!(store.set_typed(show_hint, true));
    let mut mount = tracked(
        r##"
        @fret(1)

        extern readonly show_hint: Bool

        template Editor {
            param hint_ref: NodeRef? = null
            box &receiver {
                text &hint { value: "Local hint" }
                text_input &entry {
                    described-by: hint_ref
                    labelled-by: "#hint"
                }
            }
        }
        template Field {
            param show: Bool
            box &field {
                if (show) @key("hint-branch") {
                    text &hint { value: "Field hint" }
                }
                slot control(hint_ref: &hint)
            }
        }
        template ProjectedField {
            param show: Bool
            Field(show: show) {
                slot control(hint_ref) {
                    Editor(hint_ref: hint_ref)
                }
            }
        }
        template Main {
            ProjectedField &first(show: show_hint)
            ProjectedField &second(show: true)
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [first, second]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let [first_hint, first_receiver]: [_; 2] = tree.children(first).try_into().unwrap();
    let [second_hint, second_receiver]: [_; 2] = tree.children(second).try_into().unwrap();
    let [first_local, first_entry]: [_; 2] = tree.children(first_receiver).try_into().unwrap();
    let [second_local, second_entry]: [_; 2] = tree.children(second_receiver).try_into().unwrap();
    let assert_relations = |tree: &UiTree, first, second| {
        for (entry, local, target) in [
            (first_entry, first_local, first),
            (second_entry, second_local, second),
        ] {
            let semantics = tree.authored_semantics(entry).unwrap();
            assert_eq!(semantics.described_by, target);
            assert_eq!(semantics.labelled_by, Some(local));
        }
    };
    assert_relations(&tree, Some(first_hint), Some(second_hint));

    assert!(tree.retire_occupant(first_hint).is_some());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(first), [first_hint, first_receiver]);
    assert_relations(&tree, None, Some(second_hint));

    assert!(store.set_typed(show_hint, false));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(first), [first_receiver]);
    assert_relations(&tree, None, Some(second_hint));

    assert!(store.set_typed(show_hint, true));
    mount.flush(&mut tree, &mut store).unwrap();
    let [replacement, retained_receiver]: [_; 2] = tree.children(first).try_into().unwrap();
    assert_ne!(replacement, first_hint);
    assert_eq!(retained_receiver, first_receiver);
    assert_relations(&tree, Some(replacement), Some(second_hint));

    assert!(tree.remove_subtree(second_hint));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_relations(&tree, Some(replacement), None);
}
