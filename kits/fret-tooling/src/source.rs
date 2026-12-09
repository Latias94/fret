use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// An end-exclusive range in the UTF-8 bytes of a source revision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ByteSpan {
    pub start: usize,
    pub end: usize,
}

impl From<fret_data::SourceSpan> for ByteSpan {
    fn from(span: fret_data::SourceSpan) -> Self {
        Self {
            start: span.start,
            end: span.start.saturating_add(span.len),
        }
    }
}

/// A zero-based LSP line and UTF-16 code unit offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: usize,
    pub character: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("source version changed")]
    Stale,
    #[error("edit {start}..{end} is outside the source or splits a UTF-8 scalar")]
    InvalidSpan { start: usize, end: usize },
    #[error("edited source exceeds the byte limit")]
    ByteLimitExceeded,
    #[error("duplicate or overlapping edits at byte {0}")]
    Conflict(usize),
}

/// Exact source text, identified by logical URI and content hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    uri: Arc<str>,
    version: String,
    text: Arc<str>,
    lines: Arc<[Line]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    start: usize,
    end: usize,
}

impl Source {
    pub fn new(uri: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into();
        let mut start = 0;
        let mut lines = Vec::new();
        let mut newlines = text.match_indices(['\r', '\n']).peekable();
        while let Some((end, newline)) = newlines.next() {
            lines.push(Line { start, end });
            start = end + 1;
            if newline == "\r" && newlines.peek() == Some(&(start, "\n")) {
                newlines.next();
                start += 1;
            }
        }
        lines.push(Line {
            start,
            end: text.len(),
        });
        Self {
            uri: Arc::from(uri.into()),
            version: sha256(text.as_bytes()),
            text: Arc::from(text),
            lines: lines.into(),
        }
    }

    /// Gives the same source revision a logical name in another asset provider.
    pub fn with_uri(&self, uri: impl Into<String>) -> Self {
        Self {
            uri: Arc::from(uri.into()),
            ..self.clone()
        }
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns `None` for out-of-range offsets, split scalars, or the middle of CRLF.
    pub fn position(&self, byte: usize) -> Option<Position> {
        let line = self.lines.partition_point(|line| line.start <= byte) - 1;
        let bounds = &self.lines[line];
        if byte > bounds.end {
            return None;
        }
        let character = self.text.get(bounds.start..byte)?.encode_utf16().count();
        Some(Position { line, character })
    }

    /// Returns `None` for out-of-range positions or positions inside a surrogate pair.
    pub fn byte_offset(&self, position: Position) -> Option<usize> {
        self.offset(position, false)
    }

    /// Clamps a UTF-16 column to the end of its line, as required by LSP.
    /// Returns `None` for missing lines or positions inside a surrogate pair.
    pub fn clamped_byte_offset(&self, position: Position) -> Option<usize> {
        self.offset(position, true)
    }

    fn offset(&self, position: Position, clamp: bool) -> Option<usize> {
        let bounds = self.lines.get(position.line)?;
        let mut utf16 = 0;
        for (byte, scalar) in self.text[bounds.start..bounds.end].char_indices() {
            if utf16 == position.character {
                return Some(bounds.start + byte);
            }
            utf16 += scalar.len_utf16();
            if utf16 > position.character {
                return None;
            }
        }
        (clamp || utf16 == position.character).then_some(bounds.end)
    }

    /// Validates the whole batch before returning a new source revision.
    pub fn apply(&self, expected: &str, edits: &[TextEdit]) -> Result<Self, EditError> {
        if expected != self.version {
            return Err(EditError::Stale);
        }
        if edits.is_empty() {
            return Ok(self.clone());
        }
        let mut sorted: Vec<_> = edits.iter().collect();
        sorted.sort_unstable_by_key(|edit| (edit.start, edit.end));
        let mut previous: Option<&TextEdit> = None;
        for edit in &sorted {
            if self.text.get(edit.start..edit.end).is_none() {
                return Err(EditError::InvalidSpan {
                    start: edit.start,
                    end: edit.end,
                });
            }
            if previous.is_some_and(|last| edit.start < last.end || edit.start == last.start) {
                return Err(EditError::Conflict(edit.start));
            }
            previous = Some(edit);
        }
        let mut text = String::with_capacity(self.text.len());
        let mut end = 0;
        for edit in sorted {
            text.push_str(&self.text[end..edit.start]);
            text.push_str(&edit.replacement);
            end = edit.end;
        }
        text.push_str(&self.text[end..]);
        Ok(Self::new(self.uri(), text))
    }
}

/// Lowercase SHA-256 of an exact byte sequence.
pub fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = fret_data::sha256_digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_versions_match_sha256_across_block_boundaries() {
        use sha2::{Digest, Sha256};

        let bytes = [0x5a; 120];
        for len in [0, 3, 55, 56, 63, 64, 65, bytes.len()] {
            let input = &bytes[..len];
            let expected: String = Sha256::digest(input)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(sha256(input), expected, "{len} input bytes");
            assert_eq!(
                Source::new("untitled", str::from_utf8(input).unwrap()).version(),
                expected
            );
        }
    }

    #[test]
    fn round_trips_utf16_and_rejects_split_characters_and_crlf() {
        let source = Source::new("src/a.fret", "a🦊é\r\n名\r\n");
        for (byte, line, character) in [
            (0, 0, 0),
            (1, 0, 1),
            (5, 0, 3),
            (7, 0, 4),
            (9, 1, 0),
            (12, 1, 1),
            (14, 2, 0),
        ] {
            let position = Position { line, character };
            assert_eq!(source.position(byte), Some(position));
            assert_eq!(source.byte_offset(position), Some(byte));
        }
        for byte in [2, 3, 4, 6, 8, 10, 11, 13, 15] {
            assert_eq!(source.position(byte), None);
        }
        assert_eq!(
            source.byte_offset(Position {
                line: 0,
                character: 2
            }),
            None
        );
        assert_eq!(
            source.byte_offset(Position {
                line: 0,
                character: 5
            }),
            None
        );
    }

    #[test]
    fn edits_are_atomic_and_versioned() {
        let source = Source::new("src/a.fret", "a🦊z");
        let edit = |start, end| TextEdit {
            start,
            end,
            replacement: "x".into(),
        };
        assert_eq!(source.apply("old", &[]), Err(EditError::Stale));
        assert!(matches!(
            source.apply(source.version(), &[edit(2, 5)]),
            Err(EditError::InvalidSpan { .. })
        ));
        for edits in [
            [edit(1, 5), edit(1, 5)],
            [edit(0, 5), edit(1, 6)],
            [edit(1, 1), edit(1, 5)],
        ] {
            assert_eq!(
                source.apply(source.version(), &edits),
                Err(EditError::Conflict(1))
            );
        }
        let changed = source
            .apply(source.version(), &[edit(5, 6), edit(0, 1)])
            .unwrap();
        assert_eq!(changed.text(), "x🦊x");
        assert_ne!(source.version(), changed.version());
        assert_eq!(source.text(), "a🦊z");
    }
}
