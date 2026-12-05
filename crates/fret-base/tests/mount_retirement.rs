use fret_base::{BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, WriteOutcome};
use fret_core::{ChangeSource, NodeKind, NodeStyle, RemovalLagged, SeatId, UiTree};
use fret_data::{DataStore, VirtualRowPool, parse_blueprint};

#[test]
fn base_retires_a_removed_mount_through_its_delta_after_the_removal_journal_lags() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let [mut removed, kept] = [(); 2].map(|_| {
        let blueprint = parse_blueprint(
            r#"@fret(1)
template Main { toggle { box @part(trigger) } }"#,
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
template Row { toggle &control { key: "control"; value <=> selected; box &target @part(trigger) { key: "target" } } }"#,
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
    let root = tree.find_by_key(mount.root(), "control").unwrap();
    let target = tree.find_by_key(root, "target").unwrap();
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
    let _ = store.drain_actions(&mut tree);
    base.tick(&mut tree, 1);

    pool.reconcile(&mut tree, &mut store, surface, [("new", &[][..])])
        .unwrap();
    let mount = pool.row_mount(&"new").unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "control"), Some(root));
    assert_eq!(tree.find_by_key(root, "target"), Some(target));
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
