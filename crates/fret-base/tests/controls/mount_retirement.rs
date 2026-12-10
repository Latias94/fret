use crate::fixture::find_by_key;

use fret_base::{BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, WriteOutcome};
use fret_core::{
    ChangeSource, EditPhase, EventKind, NodeKind, NodeStyle, RemovalLagged, SeatId, UiAction,
    UiTree,
};
use fret_data::{DataStore, VirtualRowPool, parse_blueprint};

#[test]
fn base_retires_a_removed_mount_through_its_delta_after_the_removal_journal_lags() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let [mut removed, kept] = [(); 2].map(|_| {
        let blueprint = parse_blueprint(
            r#"@fret(1)
export component Main() {
    toggle { row as export part trigger }
}"#,
        )
        .unwrap();
        base.mount(&mut tree, &mut store, blueprint, "Main", Default::default())
            .unwrap()
    });
    let retained = base.control(tree.children(kept.root())[0]).unwrap();
    let root = tree.children(removed.root())[0];
    let trigger = tree.children(root)[0];
    let control = base.control(root).unwrap();
    assert!(base.part_owner(trigger).is_some());
    let mut observer = tree.removal_cursor();
    assert!(tree.remove_subtree(removed.root()));
    for _ in 0..4_100 {
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        assert!(tree.remove_subtree(node));
    }
    assert!(matches!(
        tree.drain_removals(&mut observer),
        Err(RemovalLagged)
    ));

    let mut reported = false;
    base.flush_with_mount_deltas(&mut tree, &mut store, &mut removed, |_, _, _, delta| {
        assert!(delta.removed.contains(&root));
        assert!(delta.removed.contains(&trigger));
        reported = true;
    })
    .unwrap();
    assert!(reported);
    assert!(base.state(control).is_none());
    assert!(base.part_owner(trigger).is_none());
    assert!(base.state(retained).is_some());
}

#[test]
fn recycled_control_rejects_a_receipt_before_its_mount_delta_is_delivered() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let selected = store.path("selected");
    assert!(store.set(selected, false.into()));
    let module = parse_blueprint(
        r#"@fret(1)
extern selected: Bool
export component Row() {
    toggle &control(key: "control", value <=> selected) { row &target(key: "target") as export part trigger }
}"#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap();
    let mut pool = VirtualRowPool::new(module, "Row", 1, std::iter::empty::<&str>());
    pool.reconcile(&mut tree, &mut store, surface, [("old", &[][..])])
        .unwrap();
    let mount = pool.row_mount(&"old").unwrap();
    base.attach(&mut tree, &mut store, mount).unwrap();
    let _ = mount.take_delta(&mut store);
    let root = find_by_key(&tree, &store, mount, mount.root(), "control").unwrap();
    let target = find_by_key(&tree, &store, mount, root, "target").unwrap();
    let id = base.control(root).unwrap();
    let identities = [root, target].map(|node| tree.semantics_id(node));
    let commit = |base: &mut BaseRuntime, tree: &mut UiTree, store: &mut DataStore| {
        base.handle(
            tree,
            store,
            surface,
            ControlInput {
                target,
                source: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                event: ControlEvent::Commit(true.into()),
            },
        )
        .unwrap()
    };
    let stale = commit(&mut base, &mut tree, &mut store);
    let _ = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    base.tick(&mut tree, 1);

    pool.reconcile(&mut tree, &mut store, surface, [("new", &[][..])])
        .unwrap();
    let mount = pool.row_mount(&"new").unwrap();
    assert_eq!(
        find_by_key(&tree, &store, mount, mount.root(), "control"),
        Some(root)
    );
    assert_eq!(
        find_by_key(&tree, &store, mount, root, "target"),
        Some(target)
    );
    for (node, old) in [root, target].into_iter().zip(identities) {
        assert_ne!(tree.semantics_id(node), old);
    }
    assert_eq!(base.state(id).unwrap().edit_key(), Some(stale));
    let receipt = WriteOutcome::Accepted {
        canonical: true.into(),
        revision: 7,
    };
    assert!(!base.acknowledge_write(&mut tree, &mut store, stale, receipt.clone()));
    assert_eq!(base.state(id).unwrap().accepted_value(), &false.into());

    let delta = mount.take_delta(&mut store);
    assert!(delta.sessions_reset.contains(&root));
    base.reconcile(&mut tree, &mut store, mount, &delta);
    let fresh = commit(&mut base, &mut tree, &mut store);
    assert_ne!(fresh, stale);
    assert!(base.acknowledge_write(&mut tree, &mut store, fresh, receipt));
    assert_eq!(base.state(id).unwrap().accepted_value(), &true.into());
}

#[test]
fn retiring_an_edit_target_retracts_its_queued_commit() {
    for drain_through in [None, Some(EditPhase::Begin), Some(EditPhase::Commit)] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let selected = store.path("selected");
        assert!(store.set(selected, false.into()));
        let blueprint = parse_blueprint(
            r#"@fret(1)
extern selected: Bool
action notify()
export component Main() {
    toggle &control(key: "control", value <=> selected) {
        row &target(key: "target") as export part trigger
    }
    button &notice(key: "notice") {
        on click => emit notify()
    }
}"#,
        )
        .unwrap();
        let mount = base
            .mount(&mut tree, &mut store, blueprint, "Main", Default::default())
            .unwrap();
        let target = find_by_key(&tree, &store, &mount, mount.root(), "target").unwrap();
        let notice = find_by_key(&tree, &store, &mount, mount.root(), "notice").unwrap();
        let mut edit = |event| {
            base.handle(
                &mut tree,
                &mut store,
                mount.root(),
                ControlInput {
                    target,
                    source: ChangeSource::Keyboard,
                    seat: SeatId::PRIMARY,
                    event,
                },
            )
            .unwrap()
        };
        let key = edit(ControlEvent::Begin);
        if drain_through.is_some() {
            assert!(matches!(
                store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
                [UiAction::SetPath { phase: EditPhase::Begin, tx, .. }] if tx.0 == key.tx
            ));
        }
        assert_eq!(
            base.handle(
                &mut tree,
                &mut store,
                mount.root(),
                ControlInput {
                    target,
                    source: ChangeSource::Keyboard,
                    seat: SeatId::PRIMARY,
                    event: ControlEvent::Commit(true.into()),
                }
            ),
            Some(key)
        );

        // Queue an authored event alongside the edit to exercise the publication order.
        assert!(tree.trigger(notice, &EventKind::Click, ChangeSource::Keyboard));
        assert!(tree.pending_actions().iter().any(|action| matches!(action,
            UiAction::SetPath { phase: EditPhase::Commit, tx, .. } if tx.0 == key.tx
        )));
        if drain_through == Some(EditPhase::Commit) {
            let batch = store.publish_frame(&mut tree, []).unwrap();
            assert!(matches!(batch.actions.as_slice(), [commit, notice_action]
                if matches!(commit.action, UiAction::SetPath { phase: EditPhase::Commit, tx, .. } if tx.0 == key.tx)
                    && matches!(notice_action.action, UiAction::Trigger { source, .. } if source == notice)
            ));
        }
        tree.retire_occupant(target).unwrap();
        let queued: Vec<_> = tree
            .pending_actions()
            .iter()
            .filter_map(|action| match action {
                UiAction::SetPath { phase, tx, .. } if tx.0 == key.tx => Some(*phase),
                _ => None,
            })
            .collect();
        assert_eq!(
            queued.as_slice(),
            if drain_through == Some(EditPhase::Commit) {
                &[]
            } else {
                &[EditPhase::Cancel][..]
            }
        );
        assert!(!base.acknowledge_write(
            &mut tree,
            &mut store,
            key,
            WriteOutcome::Accepted {
                canonical: true.into(),
                revision: 1,
            }
        ));
        base.cancel_mount_edits(&mut tree, &mount);
        let published: Vec<_> = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .filter_map(|action| match action {
                UiAction::SetPath { phase, tx, .. } if tx.0 == key.tx => Some(phase),
                _ => None,
            })
            .collect();
        assert_eq!(published, queued);
    }
}
