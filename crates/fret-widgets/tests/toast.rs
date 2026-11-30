use std::{num::NonZeroUsize, time::Duration};

use fret_core::semantics::{LiveRegion, SemanticsRole};
use fret_core::{NodeKind, NodeStyle, UiTree};
use fret_widgets::{Toast, ToastQueue};

fn toast(message: &str, seconds: Option<u64>, live: LiveRegion) -> Toast {
    Toast {
        message: message.into(),
        timeout: seconds.map(Duration::from_secs),
        live,
    }
}

#[test]
fn stacking_limit_preserves_fifo_and_starts_the_timeout_on_promotion() {
    let mut queue = ToastQueue::new(NonZeroUsize::new(2).unwrap());
    let first = queue.push(toast("First", Some(5), LiveRegion::Polite));
    let persistent = queue.push(toast("Persistent", None, LiveRegion::Polite));
    let queued = queue.push(toast("Queued", Some(3), LiveRegion::Assertive));
    let canceled = queue.push(toast("Canceled", Some(1), LiveRegion::Polite));
    assert!(queue.visible().map(|(id, _)| id).eq([first, persistent]));
    assert!(queue.dismiss(canceled));
    assert!(!queue.dismiss(canceled));
    assert!(!queue.set_hovered(queued, true));

    assert!(!queue.tick(Duration::from_secs(4)));
    assert!(queue.visible().map(|(id, _)| id).eq([first, persistent]));
    assert!(queue.tick(Duration::from_secs(1)));
    assert!(queue.visible().map(|(id, _)| id).eq([persistent, queued]));
    assert!(!queue.tick(Duration::from_secs(2)));
    assert!(queue.tick(Duration::from_secs(1)));
    assert!(queue.visible().map(|(id, _)| id).eq([persistent]));
    assert!(!queue.tick(Duration::from_secs(60)));

    assert!(queue.dismiss(persistent));
    assert_eq!(queue.visible().len(), 0);
}

#[test]
fn hover_pauses_only_one_toast_and_a_large_tick_counts_time_after_promotion() {
    let mut queue = ToastQueue::new(NonZeroUsize::new(2).unwrap());
    let paused = queue.push(toast("Hover me", Some(4), LiveRegion::Polite));
    queue.push(toast("One", Some(2), LiveRegion::Polite));
    queue.push(toast("Two", Some(2), LiveRegion::Polite));
    let persistent = queue.push(toast("Persistent", None, LiveRegion::Assertive));
    assert!(!queue.tick(Duration::from_secs(1)));
    assert!(queue.set_hovered(paused, true));
    assert!(!queue.set_hovered(paused, true));

    assert!(queue.tick(Duration::from_secs(5)));
    assert!(queue.visible().map(|(id, _)| id).eq([paused, persistent]));
    assert!(queue.set_hovered(paused, false));
    assert!(!queue.tick(Duration::from_secs(2)));
    assert!(queue.tick(Duration::from_secs(1)));
    assert!(queue.visible().map(|(id, _)| id).eq([persistent]));
}

#[test]
fn visible_toasts_supply_native_live_region_priority_and_message() {
    let mut queue = ToastQueue::new(NonZeroUsize::new(1).unwrap());
    let polite = queue.push(toast("Saved", None, LiveRegion::Polite));
    let urgent = queue.push(toast("Connection lost", None, LiveRegion::Assertive));
    let mut tree = UiTree::new();
    for (id, role, live, label) in [
        (polite, SemanticsRole::Status, LiveRegion::Polite, "Saved"),
        (
            urgent,
            SemanticsRole::Alert,
            LiveRegion::Assertive,
            "Connection lost",
        ),
    ] {
        let (visible, toast) = queue.visible().next().unwrap();
        assert_eq!(visible, id);
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.node_mut(node)
            .and_then(|mut node| node.set_semantics(Some(toast.semantics())))
            .unwrap();
        let semantics = tree.semantic_node(node).unwrap();
        assert_eq!(semantics.role, role);
        assert_eq!(semantics.live, Some(live));
        assert_eq!(semantics.label.as_deref(), Some(label));
        assert!(queue.dismiss(id));
    }
    assert_eq!(queue.visible().len(), 0);
}
