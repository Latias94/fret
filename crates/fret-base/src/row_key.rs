use fret_core::value::NodeKey;
use fret_data::UiValue;
use smol_str::SmolStr;

/// A logical row or part identity. Numeric keys do not alias string keys.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum RowKey {
    /// A text key, including digit strings.
    String(SmolStr),
    /// A signed integer identity.
    Int(i64),
    /// An unsigned integer identity, distinct from its signed counterpart.
    Uint(u64),
}

impl RowKey {
    /// Reads a key from a text, signed integer, or unsigned integer value.
    pub fn from_value(value: &UiValue) -> Option<Self> {
        match value {
            UiValue::Str(value) => Some(Self::from(value.as_ref())),
            UiValue::I64(value) => Some(Self::Int(*value)),
            UiValue::U64(value) => Some(Self::Uint(*value)),
            _ => None,
        }
    }

    /// Converts the key to an authored value while preserving its kind.
    pub fn to_value(&self) -> UiValue {
        match self {
            Self::String(value) => UiValue::from(value.as_str()),
            Self::Int(value) => UiValue::I64(*value),
            Self::Uint(value) => UiValue::U64(*value),
        }
    }

    /// Borrows a text key. Numeric keys return `None`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value.as_str()),
            _ => None,
        }
    }

    /// Encodes the key for Core's string-only logical focus addresses.
    pub fn focus_key(&self) -> SmolStr {
        match self {
            Self::String(value) if !value.starts_with('\0') => value.clone(),
            Self::String(value) => NodeKey::Text(value).encode(),
            Self::Int(value) => NodeKey::Signed(*value).encode(),
            Self::Uint(value) => NodeKey::Unsigned(*value).encode(),
        }
    }

    /// Decodes an address produced by [`Self::focus_key`].
    pub fn from_focus_key(value: &str) -> Option<Self> {
        Some(match NodeKey::decode(value)? {
            NodeKey::Text(value) => Self::from(value),
            NodeKey::Signed(value) => Self::Int(value),
            NodeKey::Unsigned(value) => Self::Uint(value),
        })
    }
}

impl Default for RowKey {
    fn default() -> Self {
        Self::String(SmolStr::default())
    }
}

impl From<&str> for RowKey {
    fn from(value: &str) -> Self {
        Self::String(value.into())
    }
}

impl From<String> for RowKey {
    fn from(value: String) -> Self {
        Self::String(value.into())
    }
}

impl From<SmolStr> for RowKey {
    fn from(value: SmolStr) -> Self {
        Self::String(value)
    }
}

impl From<i64> for RowKey {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u64> for RowKey {
    fn from(value: u64) -> Self {
        Self::Uint(value)
    }
}
