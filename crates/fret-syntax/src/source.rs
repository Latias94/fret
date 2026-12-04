use std::ops::Deref;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(crate) enum Source {
    Shared(Arc<str>),
    Edited(Arc<String>),
}
impl Deref for Source {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Shared(source) => source,
            Self::Edited(source) => source,
        }
    }
}
/// Zero-based line and column coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub column: u32,
}
#[derive(Clone, Debug)]
pub struct LineIndex {
    source: Source,
    starts: Vec<u32>,
}
impl LineIndex {
    pub fn new(source: Arc<str>) -> Self {
        Self::from_source(Source::Shared(source))
    }
    pub(crate) fn from_source(source: Source) -> Self {
        let starts = std::iter::once(0)
            .chain(
                source
                    .bytes()
                    .enumerate()
                    .filter_map(|(i, b)| (b == b'\n').then(|| u32::try_from(i + 1).ok()).flatten()),
            )
            .collect();
        Self { source, starts }
    }
    fn line_start(&self, offset: u32) -> Option<(u32, u32)> {
        if !self.source.is_char_boundary(offset as usize) {
            return None;
        }
        let line = self.starts.partition_point(|&start| start <= offset) - 1;
        Some((line as u32, self.starts[line]))
    }
    pub fn byte_position(&self, offset: u32) -> Option<Position> {
        let (line, start) = self.line_start(offset)?;
        Some(Position {
            line,
            column: offset - start,
        })
    }
    /// Map a UTF-8 byte boundary to a zero-based UTF-16 position.
    /// The start of a CRLF and the boundary between its bytes both map to
    /// the preceding line's end column; [`Self::utf16_offset`] returns the
    /// start of the CRLF for that column.
    pub fn utf16_position(&self, offset: u32) -> Option<Position> {
        let (line, start) = self.line_start(offset)?;
        let (_, text) = self.line_text(line)?;
        let column = (offset - start) as usize;
        Some(Position {
            line,
            column: text[..column.min(text.len())].encode_utf16().count() as u32,
        })
    }
    fn line_text(&self, line: u32) -> Option<(u32, &str)> {
        let start = *self.starts.get(line as usize)?;
        let end = self
            .starts
            .get(line as usize + 1)
            .map_or(self.source.len(), |&v| v as usize);
        let text = &self.source[start as usize..end];
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
        Some((start, text))
    }
    pub fn byte_offset(&self, pos: Position) -> Option<u32> {
        let start = *self.starts.get(pos.line as usize)?;
        let offset = start.checked_add(pos.column)?;
        (self.source.is_char_boundary(offset as usize) && self.line_start(offset)?.0 == pos.line)
            .then_some(offset)
    }
    pub fn utf16_offset(&self, pos: Position) -> Option<u32> {
        let (start, text) = self.line_text(pos.line)?;
        let mut units = 0;
        for (i, c) in text.char_indices() {
            if units == pos.column {
                return Some(start + i as u32);
            }
            units += c.len_utf16() as u32;
        }
        (units == pos.column).then_some(start + text.len() as u32)
    }
}
