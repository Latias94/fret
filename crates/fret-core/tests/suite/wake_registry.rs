use fret_core::{NodeKind, NodeStyle, UiTree, WakeDemand, WakeReason};

#[test]
fn a_frame_request_wakes_only_its_presenting_surface_immediately() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.clear_dirty();
    tree.request_anim_frame(child);
    assert!(!tree.has_dirty_visuals());
    assert_eq!(
        tree.surface_wake_demand(other, 42).demand,
        WakeDemand::Parked
    );
    assert_eq!(
        tree.surface_wake_demand(surface, 42).demand,
        WakeDemand::OneShotDeadline { deadline_ns: 42 },
    );
    assert!(!tree.admit_anim_frame_requests(other));
    assert!(tree.admit_anim_frame_requests(surface));
    assert!(tree.has_dirty_surface_visuals(surface));
    assert!(!tree.has_anim_frame_request());
    assert_eq!(
        tree.surface_wake_demand(surface, 42).demand,
        WakeDemand::Parked
    );
}

#[test]
fn wake_leases_merge_by_surface_and_retire_with_their_occupant() {
    use WakeDemand::{ContinuousFrame, OneShotDeadline, Parked};

    let mut tree = UiTree::new();
    let a = tree.spawn(NodeKind::Box, NodeStyle::default());
    let b = tree.spawn(NodeKind::Box, NodeStyle::default());
    let node = tree
        .spawn_child(a, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let occupant = tree.occupant_id(node).unwrap();
    let first = OneShotDeadline { deadline_ns: 150 };
    let later = OneShotDeadline { deadline_ns: 300 };

    let timer = tree.acquire_wake_lease(a, Some(occupant), WakeReason::Toast, first);
    let background = tree.acquire_wake_lease(a, None, WakeReason::Custom("refresh"), later);
    assert_eq!(tree.surface_wake_demand(a, 100).demand, first);
    assert_eq!(tree.surface_wake_demand(b, 100).demand, Parked);
    assert!(tree.update_wake_lease(timer, ContinuousFrame));
    assert_eq!(tree.surface_wake_demand(a, 100).demand, ContinuousFrame);
    let snapshot = tree.wake_leases(a).find(|item| item.id == timer).unwrap();
    assert_eq!(snapshot.lease.owner, Some(occupant));
    assert_eq!(snapshot.lease.surface_root, a);
    assert_eq!(snapshot.lease.reason, WakeReason::Toast);
    assert_eq!(snapshot.lease.demand, ContinuousFrame);

    tree.retire_occupant(a).unwrap();
    assert!(!tree.update_wake_lease(timer, ContinuousFrame));
    assert!(!tree.release_wake_lease(timer));
    assert_eq!(tree.wake_leases(a).count(), 1);
    assert_eq!(tree.surface_wake_demand(a, 100).demand, later);

    let invalid =
        tree.acquire_wake_lease(a, Some(occupant), WakeReason::Controller, ContinuousFrame);
    let current = tree.acquire_wake_lease(a, tree.occupant_id(node), WakeReason::Controller, first);
    assert_ne!(current, timer);
    assert!(!tree.update_wake_lease(invalid, ContinuousFrame));
    let mut other_tree = UiTree::new();
    let other_root = other_tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = other_tree.acquire_wake_lease(other_root, None, WakeReason::Controller, Parked);
    assert!(!other_tree.update_wake_lease(current, ContinuousFrame));
    assert!(!tree.release_wake_lease(other));

    assert!(tree.remove_subtree(node));
    assert!(!tree.update_wake_lease(current, ContinuousFrame));
    assert_eq!(tree.surface_wake_demand(a, 100).demand, later);
    assert!(tree.remove_subtree(a));
    assert!(!tree.release_wake_lease(background));
    assert!(tree.wake_leases(a).next().is_none());
    assert_eq!(tree.surface_wake_demand(a, 100).demand, Parked);
}
