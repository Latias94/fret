use fret_inspector::{EditHistory, MergeMode};

#[test]
fn ends_coalescing_keeps_the_original_undo_and_latest_redo_across_failed_replay() {
    let mut history = EditHistory::new(2);
    history.push_with("Opacity", [(0, 1)], MergeMode::Ends, true);
    history.push_with("Opacity", [(1, 2)], MergeMode::Ends, true);
    assert_eq!(history.undo_len(), 1);
    let revision = history.revision();
    assert_eq!(history.try_undo(|_| Err("rejected")), Err("rejected"));
    assert_eq!(history.revision(), revision);
    assert_eq!(history.undo_entry().unwrap().commands, [(0, 1)]);
    assert!(history.try_undo::<()>(|_| Ok(())).unwrap());
    assert!(!history.is_dirty());
    assert_eq!(history.redo_entry().unwrap().commands, [(1, 2)]);
    assert!(history.try_redo::<()>(|_| Ok(())).unwrap());
    assert_eq!(history.revision(), revision);

    history.mark_saved();
    history.push_with("Opacity", [(2, 3)], MergeMode::Ends, true);
    assert_eq!(history.undo_len(), 2);
    assert!(history.is_dirty());
    assert!(history.try_undo::<()>(|_| Ok(())).unwrap());
    assert_eq!(history.revision(), history.save_revision());
    assert!(!history.is_dirty());
}

#[test]
fn all_coalescing_preserves_command_order_and_capacity_trims_around_cursor() {
    let mut history = EditHistory::new(2);
    history.push(1);
    history.push_with("Reorder", [2, 3], MergeMode::All, true);
    history.push_with("Reorder", [4], MergeMode::All, true);
    history.mark_saved();
    history.push_with("Selection", [5], MergeMode::Disable, false);
    assert_eq!(history.undo_len(), 2);
    let revision = history.revision();
    assert!(
        history
            .try_undo::<()>(|commands| {
                assert_eq!(commands, [5]);
                Ok(())
            })
            .unwrap()
    );
    assert_eq!(history.revision(), revision);
    assert!(
        history
            .try_undo::<()>(|commands| {
                assert_eq!(commands, [2, 3, 4]);
                Ok(())
            })
            .unwrap()
    );
    assert!(history.is_dirty());
    history.push(6);
    assert_eq!(history.redo_len(), 0);
    history.set_capacity(0);
    assert!(history.undo_entry().is_none());
    assert!(history.is_dirty());
}
