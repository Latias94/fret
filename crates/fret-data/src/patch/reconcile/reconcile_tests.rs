use super::*;

use crate::expr::{
    CompiledExpr,
    tests::{at_least, sum as add},
};
use crate::patch::test_support::{BlueprintFixture, arg, node, prop, state, template};
use crate::patch::*;
use fret_core::{ChangeSource, EditMode, UiAction};

fn tracked(source: UiBlueprint, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    source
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

fn tracked_text(
    name: &str,
    path: &str,
    tree: &mut UiTree,
    store: &mut DataStore,
) -> MountedBlueprint {
    let fixture = BlueprintFixture::default();
    let text = node("text", [prop("key", name), fixture.read("value", path)], []);
    tracked(fixture.finish([template("Main", [text])]), tree, store)
}

fn increment(fixture: &BlueprintFixture) -> BlueprintNode {
    let next = add(fixture.path("count"), CompiledExpr::literal(1_i64.into()));
    node(
        "set",
        [fixture.target("count"), fixture.expression(None, next)],
        [],
    )
}

fn rows(fixture: &BlueprintFixture) -> BlueprintNode {
    node(
        "for",
        [
            fixture.read("in", "rows"),
            prop("item", "row"),
            prop("key", "self"),
        ],
        [node("text", [fixture.read("value", "row")], [])],
    )
}

#[test]
fn diamond_publication_is_atomic_in_both_mount_orders() {
    use crate::expr::tests::product;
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
        let row_path = store.path("rows");
        assert!(store.set(host, 0_i64.into()));
        assert!(store.set(row_path, vec![1_i64.into(), 1_i64.into()].into()));
        let fixture = BlueprintFixture::default();
        let click = node(
            "on",
            [arg("click")],
            [
                increment(&fixture),
                node(
                    "write-intent",
                    [
                        fixture.target("external"),
                        fixture.expression(None, fixture.path("count")),
                    ],
                    [],
                ),
            ],
        );
        let button = node(
            "button",
            [prop("key", "step"), fixture.read("value", "count")],
            [click],
        );
        let branch = node(
            "if",
            [fixture.expression(None, at_least(fixture.path("count"), 2_i64))],
            [node(
                "text",
                [prop("key", "staged"), prop("value", "added")],
                [],
            )],
        );
        let mut source = tracked(
            fixture.finish([
                state("count", "int", 0_i64),
                node("extern", [arg("external"), arg("int")], []),
                template("Main", [button, branch]),
            ]),
            &mut tree,
            &mut store,
        );
        let button = tree.find_by_key(source.root(), "step").unwrap();
        let count = source.module_local_path(&store, button, "count").unwrap();
        let [left, right, sum] = ["left", "right", "sum"].map(|name| store.path(name));
        let read = CompiledExpr::Direct;
        let number = |value: i64| CompiledExpr::literal(value.into());
        store
            .replace_computed([
                (sum, Some(add(read(left), read(right)))),
                (right, Some(product(read(count), number(4)))),
                (left, Some(add(read(count), number(2)))),
            ])
            .unwrap();
        let mut a = tracked_text("left", "left", &mut tree, &mut store);
        let mut b = tracked_text("right", "right", &mut tree, &mut store);
        let fixture = BlueprintFixture::default();
        let sum_text = node(
            "text",
            [prop("key", "sum"), fixture.read("value", "sum")],
            [],
        );
        let branch = node(
            "if",
            [fixture.expression(None, at_least(fixture.path("sum"), 12_i64))],
            [rows(&fixture)],
        );
        let mut consumer = tracked(
            fixture.finish([template("Main", [sum_text, branch])]),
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

        assert!(store.set(row_path, vec![1_i64.into(), 2_i64.into()].into()));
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
    let fixture = BlueprintFixture::default();
    let branch = node(
        "if",
        [fixture.expression(None, fixture.path("show"))],
        [node("box", [prop("key", "child")], [])],
    );
    let mut mount = tracked(
        fixture.finish([template("Main", [branch])]),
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
    let fixture = BlueprintFixture::default();
    let button = node(
        "box",
        [prop("key", "button")],
        [node("on", [arg("click")], [increment(&fixture)])],
    );
    let mut mount = tracked(
        fixture.finish([state("count", "int", 0_i64), template("Main", [button])]),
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
        let fixture = BlueprintFixture::default();
        let editor = node(
            "text_input",
            [
                prop("key", "editor"),
                fixture.write("bind:value", "saved", fixture.path("saved")),
            ],
            [],
        );
        let mut lost = tracked(
            fixture.finish([
                state("saved", "string", "draft"),
                template("Main", [editor]),
            ]),
            &mut tree,
            &mut store,
        );
        let mut sibling = tracked_text("alive", "input", &mut tree, &mut store);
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
    let fixture = BlueprintFixture::default();
    let detail = node(
        "if",
        [fixture.expression(None, fixture.path("shown"))],
        [node(
            "text",
            [prop("key", "detail"), prop("value", "Detail")],
            [],
        )],
    );
    let panel = node(
        "box",
        [prop("part", "content"), prop("key", "panel")],
        [
            node(
                "text",
                [prop("key", "message"), fixture.read("value", "payload")],
                [],
            ),
            detail,
        ],
    );
    let dialog = node(
        "dialog",
        [prop("key", "dialog"), fixture.read("open", "shown")],
        [panel],
    );
    let mut mount = fixture
        .finish([template("Main", [dialog])])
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
#[cfg(feature = "hot-reload")]
fn deep_mount_reload_rollback_and_drop_fit_a_debug_thread() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let body = (0..60).fold(
                node("text", [prop("key", "deep"), prop("value", "old")], []),
                |child, _| node("box", [], [child]),
            );
            let source = BlueprintFixture::default().finish([template("Main", [body])]);
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mut reloaded = source.clone();
            let mut mount = tracked(source, &mut tree, &mut store);
            let leaf = tree.find_by_key(mount.root(), "deep").unwrap();
            mount.take_delta(&mut store);
            let mut child = &mut reloaded.declarations[0];
            while !child.children.is_empty() {
                child = &mut child.children[0];
            }
            Arc::make_mut(&mut child.entries)[1].value = crate::PropExpr::Literal("new".into());
            patch_blueprint(&mut tree, &mut store, &mut mount, reloaded.clone()).unwrap();
            assert_eq!(tree.kind(leaf), Some(&NodeKind::Text("new".into())));

            let row_path = store.path("rows");
            assert!(store.set(row_path, vec![1_i64.into(), 1_i64.into()].into()));
            let fixture = BlueprintFixture::default();
            reloaded.declarations[0].children.push(rows(&fixture));
            let rejected = fixture.finish(reloaded.declarations);
            assert!(patch_blueprint(&mut tree, &mut store, &mut mount, rejected).is_err());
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
    let fixture = BlueprintFixture::default();
    let branch = node(
        "if",
        [fixture.expression(None, at_least(fixture.path("epoch"), 0_i64))],
        [
            node(
                "text",
                [prop("@handle", "caption"), prop("value", "Caption")],
                [],
            ),
            node(
                "button",
                [prop("@handle", "target"), prop("labelled-by", "#caption")],
                [],
            ),
        ],
    );
    let source = fixture.finish([template("Main", [branch])]);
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
    let fixture = BlueprintFixture::default();
    let show = || {
        node(
            "param",
            [arg("show"), prop("required", true), prop("type", "bool")],
            [],
        )
    };
    let editor = template(
        "Editor",
        [
            fixture.typed(
                node(
                    "param",
                    [arg("hint_ref"), arg(UiValue::Null), prop("type", "string?")],
                    [],
                ),
                "NodeRef?",
            ),
            node(
                "box",
                [prop("@handle", "receiver")],
                [
                    node(
                        "text",
                        [prop("@handle", "hint"), prop("value", "Local hint")],
                        [],
                    ),
                    node(
                        "text_input",
                        [
                            prop("@handle", "entry"),
                            fixture.read("described-by", "hint_ref"),
                            prop("labelled-by", "#hint"),
                        ],
                        [],
                    ),
                ],
            ),
        ],
    );
    let field = template(
        "Field",
        [
            show(),
            node(
                "box",
                [prop("@handle", "field")],
                [
                    node(
                        "if",
                        [
                            fixture.expression(None, fixture.path("show")),
                            prop("@site-key", "hint-branch"),
                        ],
                        [node(
                            "text",
                            [prop("@handle", "hint"), prop("value", "Field hint")],
                            [],
                        )],
                    ),
                    node(
                        "slot",
                        [arg("control"), fixture.read("hint_ref", "&hint")],
                        [],
                    ),
                ],
            ),
        ],
    );
    let projected = template(
        "ProjectedField",
        [
            show(),
            node(
                "use",
                [arg("Field"), fixture.read("show", "show")],
                [node(
                    "slot",
                    [arg("control"), prop("@slot-import:hint_ref", "hint_ref")],
                    [node(
                        "use",
                        [arg("Editor"), fixture.read("hint_ref", "hint_ref")],
                        [],
                    )],
                )],
            ),
        ],
    );
    let main = template(
        "Main",
        [
            node(
                "use",
                [
                    arg("ProjectedField"),
                    prop("@handle", "first"),
                    fixture.read("show", "show_hint"),
                ],
                [],
            ),
            node(
                "use",
                [
                    arg("ProjectedField"),
                    prop("@handle", "second"),
                    prop("show", true),
                ],
                [],
            ),
        ],
    );
    let mut mount = tracked(
        fixture.finish([
            node(
                "extern",
                [arg("show_hint"), arg("bool"), prop("read-only", true)],
                [],
            ),
            editor,
            field,
            projected,
            main,
        ]),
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
