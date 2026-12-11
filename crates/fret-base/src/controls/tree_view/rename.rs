use crate::runtime::presenting_root;
use fret_core::{
    OccupantId,
    text::{TextContent, TextEditConfig},
};

use super::*;

#[derive(Debug)]
pub(super) struct Rename {
    pub(super) key: RowKey,
    baseline: SmolStr,
    name_revision: u64,
    pub(super) editor: NodeId,
    token: SlotToken,
    pub(super) seat: SeatId,
    pub(super) surface: NodeId,
    presenting: NodeId,
    temporary_editor: Option<OccupantId>,
}

impl TreeView {
    fn rename_binding_is_live(&self, tree: &UiTree, rename: &Rename) -> bool {
        self.slot_token_by_key(&rename.key) == Some(rename.token)
            && self
                .rows
                .as_ref()
                .and_then(|rows| rows.bound_parts(tree, &rename.key))
                .and_then(|parts| parts.input)
                == Some(rename.editor)
            && self
                .rows
                .as_ref()
                .and_then(|rows| rows.pool.row_mount(&rename.key))
                .is_some_and(|mount| within(tree, rename.editor, mount.root()))
    }

    pub(super) fn rename_is_eligible(&self, tree: &UiTree, root: NodeId, rename: &Rename) -> bool {
        self.model.focus_index(&rename.key).is_some()
            && rename.presenting == presenting_root(tree, root)
            && tree.focus_surface(rename.seat) == Some(rename.surface)
            && tree.window_has_focus(rename.surface)
            && tree.can_interact_for_seat(
                rename.surface,
                rename.seat,
                rename.editor,
                Interaction::Edit,
            )
            && self.rename_binding_is_live(tree, rename)
    }
}

impl BaseRuntime {
    /// Enters the F2 inline editor for a row addressed by [`TreeView::row_key`].
    pub fn rename_tree_row(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        RowKey::from_focus_key(key)
            .is_some_and(|key| self.rename_tree_row_by_key(tree, store, surface, id, &key, seat))
    }

    /// Enters the F2 inline editor for a row by its literal, typed key.
    pub fn rename_tree_row_by_key(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        key: &RowKey,
        seat: SeatId,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        if !self.owns(tree, store)
            || seat != SeatId::PRIMARY
            || control.secret
            || !control.actions.contains_key(&("rename", control.root))
            || !self.focus_tree_item_by_key(tree, surface, id, key, seat)
            || self.refresh_tree_view(tree, store, id).is_err()
        {
            return false;
        }
        self.start_tree_rename(tree, surface, id, key, seat)
    }

    pub(super) fn begin_tree_rename(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        if seat != SeatId::PRIMARY
            || control.secret
            || !control.actions.contains_key(&("rename", control.root))
        {
            return false;
        }
        let root = control.root;
        if let Some(key) = tree
            .focused_for_seat(seat)
            .and_then(|node| view.row_typed_key(node))
            .cloned()
        {
            if let Some(view) = self.tree_view_mut(id) {
                view.focus_requests.cancel(seat);
                view.land_cursor(tree.seat_stamp(seat), key.clone());
            }
            return self.start_tree_rename(tree, surface, id, &key, seat);
        }
        if self
            .tree_view_mut(id)
            .is_some_and(|view| view.focus_requests.request_rename(tree, root, seat))
        {
            return true;
        }
        let Some(key) = self
            .tree_view(id)
            .and_then(|view| view.active_entry(tree, &self.controls[id].accepted, seat))
            .map(|entry| entry.key.clone())
        else {
            return false;
        };
        if !self.focus_tree_item_by_key(tree, surface, id, &key, seat) {
            return false;
        }
        if let Some(view) = self.tree_view_mut(id) {
            view.focus_requests.request_rename(tree, root, seat);
        }
        self.refresh_tree_view(tree, store, id).is_ok()
    }

    pub(super) fn start_tree_rename(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &RowKey,
        seat: SeatId,
    ) -> bool {
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        let Some(entry) = view
            .model
            .get(key)
            .filter(|_| view.focus_requests.cursor(tree.seat_stamp(seat)) == Some(key))
        else {
            return false;
        };
        let Some(editor) = view
            .rows
            .as_ref()
            .and_then(|rows| rows.bound_parts(tree, key))
            .and_then(|parts| parts.input)
        else {
            return false;
        };
        let Some(token) = view.slot_token_by_key(key) else {
            return false;
        };
        if tree.semantic_flags(editor).contains(SemanticsFlags::SECRET) {
            return false;
        }
        let baseline = entry.row.label.clone();
        let name_revision = entry.name_revision;
        self.cancel_tree_rename(tree, id, false);
        let temporary_editor = tree.occupant_id(editor).filter(|_| {
            matches!(tree.kind(editor), Some(fret_core::NodeKind::Text(_)))
                && tree.is_text_selectable(editor)
                && tree
                    .text_edit(editor)
                    .and_then(|edit| edit.config())
                    .is_none()
        });
        if temporary_editor.is_some() {
            tree.set_text_input(editor, Some(TextEditConfig::default()));
        }
        activation(tree, editor, FocusMode::All, ControlKeys::empty());
        let _ = tree
            .node_mut(editor)
            .and_then(|mut node| node.set_text(baseline.as_str()));
        let key = key.clone();
        let presenting = presenting_root(tree, self.controls[id].root);
        if let Some(view) = self.tree_view_mut(id) {
            view.rename = Some(Rename {
                key,
                baseline,
                name_revision,
                editor,
                token,
                seat,
                surface,
                presenting,
                temporary_editor,
            });
        }
        self.project(tree, id);
        if tree.set_focus_for_seat(surface, seat, editor) {
            tree.set_text_editing(editor, true);
            if tree.is_text_editing(editor)
                && let Some(edit) = tree.text_edit(editor)
            {
                let end = edit.draft().encode_utf16().count();
                let _ = tree.set_text_selection_utf16(editor, [0, end]);
                return true;
            }
        }
        self.cancel_tree_rename(tree, id, true);
        self.project(tree, id);
        false
    }

    pub(in crate::runtime) fn cancel_tree_rename(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        restore_focus: bool,
    ) {
        let Some(view) = self.tree_view_mut(id) else {
            return;
        };
        let Some(rename) = view.rename.take() else {
            return;
        };
        view.invalidate_rows();
        let live = view.rename_binding_is_live(tree, &rename);
        if live {
            let _ = tree.cancel_text_editing(rename.editor);
        }
        if let Some(editor) = rename
            .temporary_editor
            .filter(|editor| editor.is_live_in(tree))
        {
            tree.set_text_input(editor.node, None);
        }
        let root = self.controls[id].root;
        if restore_focus
            && rename.presenting == presenting_root(tree, root)
            && tree.window_has_focus(rename.surface)
            && tree.focus_surface(rename.seat) == Some(rename.surface)
            && live
            && tree.focused_for_seat(rename.seat) == Some(rename.editor)
        {
            let _ = tree.set_focus_for_seat(rename.surface, rename.seat, root);
        }
        tree.request_anim_frame(rename.surface);
    }

    pub(super) fn commit_tree_rename(
        &mut self,
        tree: &mut UiTree,
        _store: &DataStore,
        id: ControlId,
        restore_focus: bool,
    ) {
        let Some(view) = self.tree_view(id) else {
            return;
        };
        let Some(rename) = &view.rename else {
            return;
        };
        let Some(control) = self.state(id) else {
            return;
        };
        if !control.secret
            && view.rename_is_eligible(tree, control.root, rename)
            && (!restore_focus || tree.focused_for_seat(rename.seat) == Some(rename.editor))
            && tree.marked_range_utf16(rename.editor).is_none()
            && !tree
                .semantic_flags(rename.editor)
                .contains(SemanticsFlags::SECRET)
            && view
                .model
                .get(&rename.key)
                .is_some_and(|entry| entry.name_revision == rename.name_revision)
            // Core may already have settled the draft on Enter or blur.
            && let Some(TextContent::Plain(label)) = tree.text_content(rename.editor)
            && label != rename.baseline.as_str()
            && let Some(&route) = control.actions.get(&("rename", control.root))
        {
            let payload = UiValue::Object(Arc::new(
                [
                    ("key".into(), rename.key.to_value()),
                    ("label".into(), UiValue::from(label)),
                ]
                .into_iter()
                .collect(),
            ));
            let input = fret_core::input::AuthoredEventInput {
                payload: Some(payload),
                source_kind: ChangeSource::Keyboard,
                seat: rename.seat,
                surface: tree.surface_origin(rename.surface),
                tx: TransactionId::allocate(),
                point: None,
                command_context: None,
            };
            route.dispatch(
                tree,
                control.root,
                rename.editor,
                &fret_core::EventKind::named("rename"),
                input,
            );
        }
        self.cancel_tree_rename(tree, id, restore_focus);
        self.project(tree, id);
    }
}
