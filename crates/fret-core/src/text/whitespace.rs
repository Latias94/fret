use super::{Affinity, WhiteSpace};

#[derive(Debug)]
struct Edit {
    source: usize,
    source_end: usize,
    display: usize,
    display_end: usize,
}

#[derive(Debug, Default)]
pub(super) struct WhiteSpaceMap {
    text: String,
    edits: Vec<Edit>,
}

impl WhiteSpaceMap {
    pub(super) fn collapse(&mut self, text: &str, mode: WhiteSpace) -> bool {
        let Self {
            text: output,
            edits,
        } = self;
        output.clear();
        edits.clear();
        let collapses = match mode {
            WhiteSpace::Normal | WhiteSpace::NoWrap => |ch: char| ch.is_ascii_whitespace(),
            WhiteSpace::PreLine => |ch| matches!(ch, ' ' | '\t'),
            WhiteSpace::Pre | WhiteSpace::PreWrap => return false,
        };
        let mut chars = text.char_indices().peekable();
        let mut copied = 0;
        let mut after_break = true;
        while let Some((start, ch)) = chars.next() {
            if !collapses(ch) {
                after_break = is_break(ch);
                continue;
            }
            while chars.next_if(|&(_, ch)| collapses(ch)).is_some() {}
            let end = chars.peek().map_or(text.len(), |&(index, _)| index);
            let replacement = if after_break || chars.peek().is_none_or(|&(_, ch)| is_break(ch)) {
                ""
            } else {
                " "
            };
            if &text[start..end] != replacement {
                output.push_str(&text[copied..start]);
                let display = output.len();
                output.push_str(replacement);
                edits.push(Edit {
                    source: start,
                    source_end: end,
                    display,
                    display_end: output.len(),
                });
                copied = end;
            }
        }
        if edits.is_empty() {
            return false;
        }
        output.push_str(&text[copied..]);
        true
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn display_byte(&self, source: usize) -> usize {
        let before = self.edits.partition_point(|edit| edit.source < source);
        self.edits[..before].last().map_or(source, |edit| {
            edit.display_end + source.saturating_sub(edit.source_end)
        })
    }

    pub(super) fn source_byte(&self, display: usize, affinity: Affinity) -> usize {
        let before = self.edits.partition_point(|edit| {
            edit.display < display
                || (edit.display == display
                    && edit.display_end == display
                    && affinity == Affinity::Downstream)
        });
        self.edits[..before].last().map_or(display, |edit| {
            edit.source_end + display.saturating_sub(edit.display_end)
        })
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        self.text.capacity() + self.edits.capacity() * size_of::<Edit>()
    }
}

fn is_break(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}
