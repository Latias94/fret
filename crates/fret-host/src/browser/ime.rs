use std::fmt;

use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, OccupantId, SeatId, UiTree,
    behaviors::Interaction,
    input::ShortcutPlatform,
    text::{DocRevision, ImePurpose, TextLayoutCache, Utf16Range},
};
use fret_render::Rect;
use unicode_segmentation::UnicodeSegmentation;

use super::BrowserCoordinates;

const SURROUNDING_GRAPHEMES: usize = 64;
const COMPOSITION_TAIL_NS: u64 = 100_000_000;

/// A textarea value and selection, relative to a grapheme-aligned document window.
#[derive(Clone, PartialEq, Eq)]
pub struct SurroundingText {
    pub text: String,
    pub document_start_utf16: usize,
    pub selection_utf16: Utf16Range,
    pub selection_backward: bool,
}

impl fmt::Debug for SurroundingText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SurroundingText")
            .field("document_start_utf16", &self.document_start_utf16)
            .field("selection_utf16", &self.selection_utf16)
            .finish_non_exhaustive()
    }
}

/// Current fixed-position textarea projection in visual viewport CSS coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ImeProxySnapshot {
    pub target: OccupantId,
    pub caret_css: Rect,
    pub input_mode: &'static str,
    pub enter_key_hint: Option<&'static str>,
    /// Leave the textarea's value and selection alone during an active DOM composition.
    pub surrounding: Option<SurroundingText>,
}

impl ImeProxySnapshot {
    /// Preserve native keyboard focus on iOS without triggering Safari's input zoom.
    pub const FONT_SIZE_PX: u8 = 16;
}

/// The action to take synchronously while still in the original key handler.
#[derive(Debug, Clone, PartialEq)]
pub enum BrowserKeyDown {
    Dispatch(InputEvent),
    /// Allow the browser to deliver composition, text input or a native clipboard event.
    BrowserDefault,
    PreventDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserInputPhase {
    BeforeInput { cancelable: bool },
    Input,
}

/// Normalized DOM input types. Clipboard and composition events have their own handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserTextEdit<'a> {
    Insert(&'a str),
    DeleteBackward,
    DeleteForward,
    LineBreak,
    Composition,
    Clipboard,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BrowserTextResult {
    pub prevent_default: bool,
    pub consumed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EditorSession {
    root: NodeId,
    target: OccupantId,
    focus_revision: u64,
    incarnation: u64,
}

impl EditorSession {
    fn current(tree: &UiTree, root: NodeId) -> Option<Self> {
        let id = tree.focused()?;
        let edit = tree.text_edit(id)?;
        (edit.is_editing()
            && tree.window_has_focus(root)
            && tree.can_interact_in(root, id, Interaction::Edit))
        .then_some(Self {
            root,
            target: tree.occupant_id(id)?,
            focus_revision: tree.focus_revision_for_seat(SeatId::PRIMARY),
            incarnation: edit.editor_incarnation(),
        })
    }
}

#[derive(Debug, Default)]
pub struct ImeProxy {
    editor: Option<EditorSession>,
    composition: Option<DocRevision>,
    enter_lock: Option<u64>,
    held_enter: bool,
}

impl ImeProxy {
    /// In the primary `pointerdown` handler, dispatch the pointer first and call this while
    /// still in the same turn. `focus` calls `preventDefault()` and focuses the textarea with
    /// `{ preventScroll: true }`. A hit on an eligible editor must agree with retained focus.
    pub fn focus_on_pointer_down(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        point: [f32; 2],
        focus: impl FnOnce(OccupantId),
    ) -> bool {
        let Some(hit) = tree.hit_test(root, point) else {
            return false;
        };
        let Some(editor) =
            EditorSession::current(tree, root).filter(|editor| editor.target.node == hit)
        else {
            return false;
        };
        self.bind(Some(editor));
        focus(editor.target);
        true
    }

    /// Updates geometry and keyboard hints after layout. Programmatic focus (including ARIA
    /// focus) can bind the proxy through this same projection.
    pub fn synchronize(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        coordinates: BrowserCoordinates,
    ) -> Option<ImeProxySnapshot> {
        let editor = EditorSession::current(tree, root);
        self.bind(editor);
        let editor = editor?;
        let query = tree.ime_query(root, text)?;
        let edit = tree.text_edit(query.node)?;
        let config = edit.config()?;
        let input_mode = config.input_mode.map_or_else(
            || match query.purpose {
                ImePurpose::Normal | ImePurpose::Password => "text",
                ImePurpose::Number => "numeric",
                ImePurpose::Decimal => "decimal",
                ImePurpose::Email => "email",
                ImePurpose::Url => "url",
                ImePurpose::Phone => "tel",
                ImePurpose::Search => "search",
            },
            |mode| mode.as_str(),
        );
        let surrounding =
            (self.composition.is_none() && query.marked_range_utf16.is_none()).then(|| {
                if query.purpose == ImePurpose::Password {
                    surrounding_text("", 0, 0..0)
                } else {
                    surrounding_text(edit.draft(), edit.caret(), edit.selection())
                }
            });
        Some(ImeProxySnapshot {
            target: editor.target,
            caret_css: coordinates.css_rect(query.cursor_area),
            input_mode,
            enter_key_hint: config.enter_key_hint.map(|hint| hint.as_str()),
            surrounding,
        })
    }

    fn bind(&mut self, editor: Option<EditorSession>) {
        if self.editor != editor {
            *self = Self {
                editor,
                ..Self::default()
            };
        }
    }

    fn current(&self, tree: &UiTree, root: NodeId) -> Option<NodeId> {
        let editor = self.editor?;
        (EditorSession::current(tree, root) == Some(editor)).then_some(editor.target.node)
    }

    pub fn blur(&mut self, tree: &mut UiTree, root: NodeId) {
        if let Some(id) = self.current(tree, root) {
            let _ = tree.discard_text_preedit(root, id);
            tree.finish_ime_key_sequence(root);
        }
        *self = Self::default();
    }

    pub fn composition_start(&mut self, tree: &mut UiTree, root: NodeId) -> bool {
        let Some(id) = self.current(tree, root) else {
            return false;
        };
        self.enter_lock = None;
        self.held_enter = false;
        tree.resume_text_ime(root, id);
        self.composition = tree.text_edit(id).map(|edit| edit.doc_revision());
        self.composition.is_some()
    }

    fn composing(&self, tree: &UiTree, root: NodeId) -> Option<NodeId> {
        let id = self.current(tree, root)?;
        (tree.text_edit(id)?.doc_revision() == self.composition?).then_some(id)
    }

    pub fn composition_update(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        text: &str,
        selection_utf16: Option<Utf16Range>,
    ) -> bool {
        let Some(id) = self.composing(tree, root) else {
            return false;
        };
        let result = tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: text.into(),
                selection_utf16,
            },
            Default::default(),
        );
        self.composition = tree.text_edit(id).map(|edit| edit.doc_revision());
        result.consumed
    }

    pub fn composition_end(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        text: &str,
        monotonic_ns: u64,
    ) -> bool {
        let id = self.composing(tree, root);
        self.composition = None;
        let Some(id) = id else {
            return false;
        };
        let consumed = if text.is_empty() {
            tree.discard_text_preedit(root, id)
        } else {
            tree.dispatch(
                root,
                InputEvent::TextCommit(text.into()),
                Default::default(),
            )
            .consumed
        };
        // The DOM adapter owns the terminating key. Retire the core's native handoff so a
        // subsequent intentional Enter follows the ordinary keyboard route.
        tree.finish_ime_key_sequence(root);
        self.enter_lock = Some(monotonic_ns.saturating_add(COMPOSITION_TAIL_NS));
        consumed
    }

    pub(super) fn key_down(
        &mut self,
        stroke: KeyStroke,
        repeat: bool,
        dom_composing: bool,
        monotonic_ns: u64,
        shortcuts: ShortcutPlatform,
    ) -> BrowserKeyDown {
        if dom_composing || self.composition.is_some() {
            return BrowserKeyDown::BrowserDefault;
        }
        if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter)
            && !stroke.modifiers.shortcut()
        {
            if self.held_enter
                || self
                    .enter_lock
                    .take()
                    .is_some_and(|until| monotonic_ns <= until)
            {
                self.held_enter = true;
                return BrowserKeyDown::PreventDefault;
            }
        } else {
            self.enter_lock = None;
        }
        let printable = matches!(
            &stroke.key,
            KeyCode::Character(_)
                | KeyCode::Space
                | KeyCode::Numpad0
                | KeyCode::Numpad1
                | KeyCode::Numpad2
                | KeyCode::Numpad3
                | KeyCode::Numpad4
                | KeyCode::Numpad5
                | KeyCode::Numpad6
                | KeyCode::Numpad7
                | KeyCode::Numpad8
                | KeyCode::Numpad9
                | KeyCode::NumpadAdd
                | KeyCode::NumpadSubtract
                | KeyCode::NumpadMultiply
                | KeyCode::NumpadDivide
                | KeyCode::NumpadDecimal
        );
        if self.editor.is_some() && printable && !stroke.modifiers.ctrl && !stroke.modifiers.meta
            || [b'c', b'x', b'v']
                .into_iter()
                .any(|key| stroke.primary_letter_for(shortcuts, key))
        {
            return BrowserKeyDown::BrowserDefault;
        }
        BrowserKeyDown::Dispatch(InputEvent::KeyDown { stroke, repeat })
    }

    /// Returns true if the adapter also owns the release of a swallowed Enter.
    pub fn swallow_key_up(&mut self, key: &KeyCode) -> bool {
        matches!(key, KeyCode::Enter | KeyCode::NumpadEnter) && std::mem::take(&mut self.held_enter)
    }

    /// Accepts printable payloads from DOM input only. A cancelable `beforeinput` owns the
    /// mutation and prevents its corresponding `input`. Other mutations arrive via `input`.
    pub fn text_input(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        phase: BrowserInputPhase,
        edit: BrowserTextEdit<'_>,
        monotonic_ns: u64,
    ) -> BrowserTextResult {
        let Some(id) = self.current(tree, root) else {
            return BrowserTextResult::default();
        };
        if self.composition.is_some()
            || matches!(
                edit,
                BrowserTextEdit::Composition | BrowserTextEdit::Clipboard
            )
            || phase == (BrowserInputPhase::BeforeInput { cancelable: false })
        {
            return BrowserTextResult::default();
        }
        let prevent_default = matches!(phase, BrowserInputPhase::BeforeInput { cancelable: true });
        let key = |key| InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Default::default()),
            repeat: false,
        };
        let event = match edit {
            BrowserTextEdit::Insert(text) => {
                tree.resume_text_ime(root, id);
                InputEvent::TextCommit(text.into())
            }
            BrowserTextEdit::DeleteBackward => key(KeyCode::Backspace),
            BrowserTextEdit::DeleteForward => key(KeyCode::Delete),
            BrowserTextEdit::LineBreak => {
                if self.held_enter
                    || self
                        .enter_lock
                        .take()
                        .is_some_and(|until| monotonic_ns <= until)
                {
                    return BrowserTextResult {
                        prevent_default,
                        consumed: true,
                    };
                }
                key(KeyCode::Enter)
            }
            BrowserTextEdit::Composition | BrowserTextEdit::Clipboard => {
                return BrowserTextResult::default();
            }
        };
        let consumed = tree.dispatch(root, event, Default::default()).consumed;
        BrowserTextResult {
            prevent_default,
            consumed,
        }
    }
}

fn surrounding_text(
    draft: &str,
    caret: usize,
    selection: std::ops::Range<usize>,
) -> SurroundingText {
    let mut left = draft[..caret].grapheme_indices(true).rev();
    let (mut start, left_count) = left
        .by_ref()
        .take(SURROUNDING_GRAPHEMES / 2)
        .fold((caret, 0), |(_, count), (index, _)| (index, count + 1));
    let (end, right_count) = draft[caret..]
        .graphemes(true)
        .take(SURROUNDING_GRAPHEMES - left_count)
        .fold((caret, 0), |(end, count), cluster| {
            (end + cluster.len(), count + 1)
        });
    if let Some((index, _)) = left
        .take(SURROUNDING_GRAPHEMES - left_count - right_count)
        .last()
    {
        start = index;
    }
    let relative = |byte: usize| draft[start..byte.clamp(start, end)].encode_utf16().count();
    SurroundingText {
        text: draft[start..end].to_owned(),
        document_start_utf16: draft[..start].encode_utf16().count(),
        selection_utf16: Utf16Range::new(relative(selection.start), relative(selection.end)),
        selection_backward: caret < selection.end,
    }
}
