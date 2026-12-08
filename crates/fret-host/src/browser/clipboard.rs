use fret_core::{ClipboardIntent, ClipboardRequest, NodeId, UiTree};

/// Synchronous `ClipboardEvent.clipboardData` access within a native copy, cut or paste.
pub trait ClipboardEventData {
    fn read_text(&mut self) -> Option<String>;
    fn write_text(&mut self, text: &str) -> bool;
}

/// Handles a native DOM clipboard event. Prevent its default action when this returns true.
/// A cut is applied only after a successful write, using the request's editor revision.
pub fn native_clipboard(
    tree: &mut UiTree,
    root: NodeId,
    intent: ClipboardIntent,
    clipboard: &mut impl ClipboardEventData,
) -> bool {
    let Some(request) = tree.request_clipboard(root, intent) else {
        return false;
    };
    match intent {
        ClipboardIntent::Paste => clipboard
            .read_text()
            .is_some_and(|text| tree.apply_clipboard_paste(request, &text)),
        ClipboardIntent::Copy | ClipboardIntent::Cut => {
            let written = tree
                .clipboard_text(request)
                .is_some_and(|text| clipboard.write_text(text));
            if written && intent == ClipboardIntent::Cut {
                let _ = tree.confirm_clipboard_cut(request);
            }
            written
        }
    }
}

/// Runs Fret dispatch and starts a clipboard operation in the same user-activated DOM handler.
/// Read `navigator.userActivation.isActive` at the call site. The `begin` callback can start
/// a browser promise immediately. On completion, apply paste or confirm cut with the captured
/// request so a late reply cannot change a different document, selection, or recycled row.
pub fn dispatch_activated_clipboard<T>(
    tree: &mut UiTree,
    user_activation: bool,
    dispatch: impl FnOnce(&mut UiTree) -> Option<ClipboardRequest>,
    begin: impl FnOnce(&mut UiTree, ClipboardRequest) -> T,
) -> Option<T> {
    if !user_activation {
        return None;
    }
    let request = dispatch(tree)?;
    Some(begin(tree, request))
}
