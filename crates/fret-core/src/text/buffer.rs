use std::{
    fmt,
    hint::black_box,
    ops::{Deref, Range},
};

/// UTF-8 owned by the editor. Uniform storage also covers fields that become secret mid-session.
#[derive(Default, PartialEq, Eq)]
pub(super) struct EditBuffer(String);

impl EditBuffer {
    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn replacement(draft: &str, range: Range<usize>, text: &str) -> Option<Self> {
        if draft.get(range.clone())? == text {
            return None;
        }
        let mut result = String::with_capacity(draft.len() - range.len() + text.len());
        result.push_str(&draft[..range.start]);
        result.push_str(text);
        result.push_str(&draft[range.end..]);
        Some(Self(result))
    }

    pub(super) fn append(&mut self, text: &str) {
        self.reserve(text.len());
        self.0.push_str(text);
    }

    pub(super) fn prepend(&mut self, text: &str) {
        self.reserve(text.len());
        self.0.insert_str(0, text);
    }

    fn reserve(&mut self, extra: usize) {
        let required = self.0.len() + extra;
        if required > self.0.capacity() {
            // Grow into a separate allocation so Drop can scrub the old one before freeing it.
            let capacity = required.max(self.0.capacity().saturating_mul(2));
            let previous = std::mem::replace(self, Self(String::with_capacity(capacity)));
            self.0.push_str(previous.as_str());
        }
    }

    fn take_scrubbed(&mut self) -> Vec<u8> {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        black_box(bytes.as_slice());
        bytes
    }
}

impl Drop for EditBuffer {
    fn drop(&mut self) {
        self.take_scrubbed();
    }
}

impl From<&str> for EditBuffer {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl From<String> for EditBuffer {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl Deref for EditBuffer {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for EditBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<editor text>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubbing_overwrites_all_initialized_utf8_bytes_in_place() {
        let mut buffer = EditBuffer::from("é🔒");
        buffer.prepend("漢");
        buffer.append("a");
        let original = buffer.as_ptr();
        let cleared = buffer.take_scrubbed();
        assert_eq!(cleared.as_ptr(), original);
        assert_eq!(cleared.as_slice(), &[0; "漢é🔒a".len()]);
        assert!(buffer.is_empty());
    }
}
