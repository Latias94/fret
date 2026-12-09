use std::fmt;

use crate::value::ValueKind;

pub use fret_core::value::VectorChannel;

/// A whole path or a component of its vector value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PathAccess<P> {
    /// Path identifying the whole source value.
    pub base: P,
    /// Selected component, if the access narrows a vector or color.
    pub channel: Option<VectorChannel>,
}

impl<P> PathAccess<P> {
    /// Creates an access to the entire value.
    pub const fn whole(base: P) -> Self {
        Self {
            base,
            channel: None,
        }
    }

    /// Converts the path identifier while preserving its channel projection.
    pub fn map_base<Q>(self, map: impl FnOnce(P) -> Q) -> PathAccess<Q> {
        PathAccess {
            base: map(self.base),
            channel: self.channel,
        }
    }
}

impl<'a> PathAccess<&'a str> {
    /// Resolves a bare or brace-wrapped path using the declaration scope.
    ///
    /// An exact declared dotted key takes precedence. Otherwise a final `.x`,
    /// `.y`, `.z`, or `.w` selects a component of a declared vector. A literal
    /// bracket index always refers to the base vector. Return `Some(ValueKind::Null)`
    /// for a declared key with an unknown kind and `None` for a missing declaration.
    /// Plain paths are returned even if undeclared, for the caller to resolve.
    pub fn resolve(
        source: &'a str,
        mut declared_kind: impl FnMut(&'a str) -> Option<ValueKind>,
    ) -> Result<Self, PathAccessError> {
        // `has_slot` uses a separate symbol namespace with quoted names.
        if let Some(slot) = source.strip_prefix("@slot:")
            && !slot.trim().is_empty()
        {
            return Ok(Self::whole(source));
        }
        let source = source.trim();
        let source = if let Some(wrapped) = source.strip_prefix('{') {
            wrapped
                .strip_suffix('}')
                .ok_or(PathAccessError::InvalidPath)?
                .trim()
        } else {
            source
        };
        let tail = path_tail(source).ok_or(PathAccessError::InvalidPath)?;
        let base = &source[..source.len() - tail.len()];
        if matches!(base, "true" | "false" | "null") {
            return Err(PathAccessError::InvalidPath);
        }
        if !tail.is_empty() {
            let (index, rest) =
                literal_index(tail.trim_start()).ok_or(PathAccessError::InvalidPath)?;
            if !rest.is_empty() {
                return Err(PathAccessError::InvalidPath);
            }
            let width = vector_width(declared_kind(base)).ok_or(PathAccessError::NotVector)?;
            let channel = index
                .parse::<usize>()
                .ok()
                .filter(|index| *index < width)
                .and_then(VectorChannel::from_index)
                .ok_or(PathAccessError::ChannelOutOfRange)?;
            return Ok(Self {
                base,
                channel: Some(channel),
            });
        }
        if let Some((base, field)) = source.rsplit_once('.')
            && let Some(channel) = VectorChannel::from_name(field)
            && declared_kind(source).is_none()
            && let Some(width) = vector_width(declared_kind(base))
        {
            if channel.index() >= width {
                return Err(PathAccessError::ChannelOutOfRange);
            }
            return Ok(Self {
                base,
                channel: Some(channel),
            });
        }
        Ok(Self::whole(source))
    }
}

/// Resolves a path against declarations. See [`PathAccess::resolve`].
pub fn resolve_path_access<'a>(
    source: &'a str,
    declared_kind: impl FnMut(&'a str) -> Option<ValueKind>,
) -> Result<PathAccess<&'a str>, PathAccessError> {
    PathAccess::resolve(source, declared_kind)
}

/// A path or its vector component could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathAccessError {
    /// The path is empty or contains an invalid segment.
    InvalidPath,
    /// The requested channel belongs to a scalar value.
    NotVector,
    /// The vector or color has no such channel.
    ChannelOutOfRange,
}

impl PathAccessError {
    pub(super) const fn message(self) -> &'static str {
        match self {
            Self::InvalidPath => "expected a path or a literal vector channel",
            Self::NotVector => "indexed path must be a declared vector",
            Self::ChannelOutOfRange => "vector channel is out of range",
        }
    }
}

impl fmt::Display for PathAccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for PathAccessError {}

pub(super) fn vector_width(kind: Option<ValueKind>) -> Option<usize> {
    match kind? {
        ValueKind::Vec2 => Some(2),
        ValueKind::Vec3 => Some(3),
        ValueKind::Vec4 => Some(4),
        _ => None,
    }
}

pub(super) fn literal_index(tail: &str) -> Option<(&str, &str)> {
    let input = tail.strip_prefix('[')?.trim_start();
    let digits = input.strip_prefix('-').unwrap_or(input);
    let rest = digits.trim_start_matches(|ch: char| ch.is_ascii_digit());
    if rest.len() == digits.len() {
        return None;
    }
    let index = &input[..input.len() - rest.len()];
    Some((index, rest.trim_start().strip_prefix(']')?))
}

pub(super) fn path_tail(source: &str) -> Option<&str> {
    let token = source.starts_with('$');
    let mut rest = name_part(&source[usize::from(token)..], token)?;
    loop {
        let tail = rest
            .strip_prefix("::")
            .or_else(|| rest.strip_prefix('.'))
            .or_else(|| if token { rest.strip_prefix('-') } else { None });
        let Some(next) = tail.and_then(|tail| name_part(tail, token)) else {
            break;
        };
        rest = next;
    }
    Some(rest)
}

pub(super) fn name_part(text: &str, digit_start: bool) -> Option<&str> {
    let start = |ch: char| ch == '_' || ch.is_alphabetic() || digit_start && ch.is_ascii_digit();
    Some(
        text.strip_prefix(start)?
            .trim_start_matches(|ch: char| ch == '_' || ch.is_alphanumeric()),
    )
}
