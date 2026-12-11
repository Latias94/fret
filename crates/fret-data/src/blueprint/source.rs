use std::fmt;
use std::sync::{Arc, OnceLock, Weak};

use rustc_hash::FxHashMap;
use smol_str::SmolStr;

use crate::asset::{AssetBytes, AssetUri};

/// Exact bytes of one source revision with a lazily built physical line index.
pub struct SourceSnapshot {
    asset: Option<(AssetUri, u64)>,
    bytes: AssetBytes,
    line_offsets: OnceLock<Box<[usize]>>,
}

impl SourceSnapshot {
    #[cfg(feature = "source")]
    pub(crate) fn anonymous(text: &str) -> Self {
        Self {
            asset: None,
            bytes: AssetBytes::Shared(Arc::from(text.as_bytes())),
            line_offsets: OnceLock::new(),
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn for_package_path(path: &str, text: &str) -> Self {
        let uri = AssetUri::new(path)
            .ok()
            .or_else(|| AssetUri::new(&format!("/{path}")).ok());
        Self {
            asset: uri.map(|uri| (uri, 0)),
            bytes: AssetBytes::Shared(Arc::from(text.as_bytes())),
            line_offsets: OnceLock::new(),
        }
    }

    /// Returns the asset URI if the source was loaded through a provider.
    pub fn uri(&self) -> Option<&AssetUri> {
        self.asset.as_ref().map(|(uri, _)| uri)
    }

    /// Returns the revision assigned by the source provider, when known.
    pub fn revision(&self) -> Option<u64> {
        self.asset.as_ref().map(|(_, revision)| *revision)
    }

    /// Returns the exact source bytes used for parsing.
    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_ref()
    }

    /// Byte offsets of line starts, including the empty line after a trailing newline.
    pub fn line_offsets(&self) -> &[usize] {
        self.line_offsets.get_or_init(|| {
            std::iter::once(0)
                .chain(
                    self.bytes()
                        .iter()
                        .enumerate()
                        .filter_map(|(index, &byte)| (byte == b'\n').then_some(index + 1)),
                )
                .collect()
        })
    }

    pub(super) fn location(&self, byte: usize) -> (usize, usize, SmolStr) {
        let bytes = self.bytes();
        let byte = byte.min(bytes.len());
        let offsets = self.line_offsets();
        let line = offsets.partition_point(|&start| start <= byte);
        let start = offsets[line - 1];
        let end = offsets.get(line).copied().unwrap_or(bytes.len());
        // Syntax spans refer to valid UTF-8. An encoding error points to the first invalid
        // byte. Ignore partial scalars and any newline bytes before the span offset.
        let prefix = bytes[start..byte].utf8_chunks().next();
        let column = prefix.map_or(1, |chunk| {
            chunk.valid().trim_end_matches(['\r', '\n']).chars().count() + 1
        });
        let text = String::from_utf8_lossy(&bytes[start..end]);
        let snippet = text.trim_end_matches(['\r', '\n']);
        let limit = snippet.floor_char_boundary(snippet.len().min(256));
        (line, column, snippet[..limit].into())
    }
}

impl fmt::Debug for SourceSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SourceSnapshot")
            .field("asset", &self.asset)
            .field("byte_len", &self.bytes().len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for SourceSnapshot {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other) || (self.asset == other.asset && self.bytes() == other.bytes())
    }
}

impl Eq for SourceSnapshot {}

/// Indexes source revisions from one asset provider's revision stream.
///
/// Blueprints and diagnostics own their snapshots. The index reuses those snapshots
/// across loads and drops expired entries on the next load.
#[derive(Debug, Default)]
pub struct SourceStore {
    revisions: FxHashMap<(AssetUri, u64), Weak<SourceSnapshot>>,
}

impl SourceStore {
    /// Finds the cached snapshot for a specific URI and provider revision.
    pub fn get(&self, uri: &AssetUri, revision: u64) -> Option<Arc<SourceSnapshot>> {
        self.revisions.get(&(uri.clone(), revision))?.upgrade()
    }

    #[cfg(feature = "source")]
    pub(crate) fn prune(&mut self) {
        self.revisions.retain(|_, source| source.strong_count() > 0);
    }

    #[cfg(feature = "source")]
    pub(crate) fn retain_revision(
        &mut self,
        uri: &AssetUri,
        revision: u64,
        bytes: AssetBytes,
    ) -> Arc<SourceSnapshot> {
        if let Some(snapshot) = self.get(uri, revision) {
            return snapshot;
        }
        let key = (uri.clone(), revision);
        let snapshot = Arc::new(SourceSnapshot {
            asset: Some(key.clone()),
            bytes,
            line_offsets: OnceLock::new(),
        });
        self.revisions.insert(key, Arc::downgrade(&snapshot));
        snapshot
    }
}
