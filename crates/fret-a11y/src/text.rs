use std::{borrow::Cow, ops::Range};

use accesskit::{Node, NodeId as AccessId, Role, TextPosition, TextSelection};
use fret_core::{
    NodeId, UiTree,
    text::{Affinity, Caret, DocRevision, SemanticTextRun, TextDirection, TextEditState},
};

use crate::{Nodes, bounds, synthetic_id};

pub(super) fn without_inline_objects(text: &str) -> Cow<'_, str> {
    if text.contains('\u{fffc}') {
        Cow::Owned(text.replace('\u{fffc}', ""))
    } else {
        Cow::Borrowed(text)
    }
}

/// Applies the mounted PIN editor's replacement policy before Core's length limit.
pub(super) fn pin_replacement<'a>(tree: &UiTree, id: NodeId, text: &'a str) -> Cow<'a, str> {
    let accepts: fn(char) -> bool = match tree.state_attr(id, "data-pin-pattern") {
        Some("numeric") => |ch| ch.is_ascii_digit(),
        Some("alphanumeric") => |ch| ch.is_ascii_alphanumeric(),
        Some("any") => |ch| {
            !matches!(
                ch,
                '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{85}' | '\u{b}' | '\u{c}'
            )
        },
        _ => return Cow::Borrowed(text),
    };
    let Some(length) = tree
        .state_attr(id, "data-pin-length")
        .and_then(|length| length.parse::<usize>().ok())
    else {
        return Cow::Borrowed(text);
    };
    let Some(edit) = tree.text_edit(id) else {
        return Cow::Borrowed(text);
    };
    let maximum = edit
        .config()
        .and_then(|config| config.max_length)
        .map_or(length, |maximum| maximum.min(length));
    let draft = edit.draft();
    let range = edit.selection();
    let retained = draft[..range.start]
        .chars()
        .chain(draft[range.end..].chars())
        .take(maximum)
        .count();
    let capacity = maximum - retained;
    Cow::Owned(
        text.chars()
            .filter(|&ch| accepts(ch))
            .take(capacity)
            .collect(),
    )
}

#[derive(Debug)]
struct TextRun {
    id: AccessId,
    line: usize,
    bytes: Range<usize>,
    hard_break: bool,
    node: Node,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EditorRevision {
    document: DocRevision,
    run_epoch: u64,
    wrap_width: Option<u32>,
}

impl EditorRevision {
    pub(super) fn current(tree: &UiTree, id: NodeId, edit: &TextEditState) -> Self {
        // Caller-managed bounds may change before the editor installs its next layout.
        let wrap_width = if edit.config().is_none_or(|config| config.multiline) {
            tree.content_bounds(id).map(|bounds| bounds.width.to_bits())
        } else {
            None
        };
        Self {
            document: edit.doc_revision(),
            run_epoch: edit.text_run_epoch(),
            wrap_width,
        }
    }
}

#[derive(Debug)]
pub(super) struct PublishedText {
    value: Box<str>,
    editor: Option<EditorRevision>,
    runs: Vec<TextRun>,
}

impl PublishedText {
    pub(super) fn build(
        value: &str,
        geometry: Vec<SemanticTextRun>,
        editor: Option<EditorRevision>,
        previous: Option<Self>,
        next_id: &mut u64,
    ) -> (Self, Nodes) {
        let previous = previous.as_ref().filter(|old| {
            // A caller-managed layout can reflow text before installing editor geometry.
            old.editor == editor && (editor.is_none() || old.has_same_mapping(&geometry))
        });
        let mut prior = previous.into_iter().flat_map(|old| &old.runs).peekable();
        let mut runs = Vec::with_capacity(geometry.len());
        let mut changes = Vec::new();
        let mut finish = |run: TextRun, old: Option<&Node>| {
            if old != Some(&run.node) {
                changes.push((run.id, run.node.clone()));
            }
            runs.push(run);
        };
        let mut last = None::<(TextRun, Option<&Node>)>;
        for span in geometry {
            while prior.next_if(|old| old.line < span.line).is_some() {}
            let old = prior.next_if(|old| old.line == span.line);
            let id = old.map_or_else(|| synthetic_id(next_id), |old| old.id);
            let mut node = Node::new(Role::TextRun);
            let text = &value[span.bytes.clone()];
            if text.contains('\u{fffc}') {
                // U+200B preserves both UTF-8 and UTF-16 offsets for run geometry and selection.
                node.set_value(text.replace('\u{fffc}', "\u{200b}"));
            } else {
                node.set_value(text);
            }
            node.set_bounds(bounds(span.bounds));
            node.set_text_direction(match span.direction {
                TextDirection::Rtl => accesskit::TextDirection::RightToLeft,
                _ => accesskit::TextDirection::LeftToRight,
            });
            node.set_character_lengths(span.lengths);
            node.set_character_positions(span.positions);
            node.set_character_widths(span.widths);
            node.set_word_starts(span.word_starts);
            if let Some((mut previous, old)) = last.take() {
                if previous.line == span.line {
                    previous.node.set_next_on_line(id);
                    node.set_previous_on_line(previous.id);
                }
                finish(previous, old);
            }
            last = Some((
                TextRun {
                    id,
                    line: span.line,
                    bytes: span.bytes,
                    hard_break: span.hard_break,
                    node,
                },
                old.map(|old| &old.node),
            ));
        }
        if let Some((run, old)) = last {
            finish(run, old);
        }
        (
            Self {
                value: value.into(),
                editor,
                runs,
            },
            changes,
        )
    }

    fn has_same_mapping(&self, geometry: &[SemanticTextRun]) -> bool {
        self.runs.len() == geometry.len()
            && self.runs.iter().zip(geometry).all(|(run, span)| {
                run.line == span.line
                    && run.bytes == span.bytes
                    && run.hard_break == span.hard_break
                    && run.node.character_lengths() == span.lengths
            })
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = AccessId> + '_ {
        self.runs.iter().map(|run| run.id)
    }

    pub(super) fn selection_revision(&self) -> Option<DocRevision> {
        Some(self.editor?.document)
    }

    pub(super) fn selection(&self, edit: &TextEditState) -> Option<TextSelection> {
        self.selection_revision()?;
        let [anchor, focus] = edit.visual_selection().map(|p| self.position(p));
        Some(TextSelection { anchor, focus })
    }

    fn position(&self, Caret { byte, affinity }: Caret) -> TextPosition {
        let i = self.runs.partition_point(|run| run.bytes.start < byte);
        let preceding = &self.runs[i.saturating_sub(1)];
        let run = if affinity == Affinity::Upstream
            && !(preceding.hard_break && preceding.bytes.end == byte)
        {
            preceding
        } else {
            let i = self.runs.partition_point(|run| run.bytes.end <= byte);
            &self.runs[i.min(self.runs.len() - 1)]
        };
        let character_index = run
            .node
            .character_lengths()
            .iter()
            .scan(run.bytes.start, |end, len| {
                *end += usize::from(*len);
                Some(*end)
            })
            .take_while(|&end| end <= byte)
            .count();
        TextPosition {
            node: run.id,
            character_index,
        }
    }

    pub(super) fn utf16(&self, position: TextPosition) -> Option<(usize, Affinity)> {
        let run = self.runs.iter().find(|run| run.id == position.node)?;
        let lengths = run.node.character_lengths();
        let offset: usize = lengths
            .get(..position.character_index)?
            .iter()
            .map(|&len| usize::from(len))
            .sum();
        let byte = run.bytes.start + offset;
        let affinity = if position.character_index == lengths.len() && !run.bytes.is_empty() {
            Affinity::Upstream
        } else {
            Affinity::Downstream
        };
        Some((self.value.get(..byte)?.encode_utf16().count(), affinity))
    }
}
