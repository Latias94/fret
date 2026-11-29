//! Logical asset names and synchronous provider polling for `.fret` imports.

use crate::blueprint::{
    BlueprintError, SourceSpan, UiBlueprint, invalid, parse_blueprint_with_file_id, source_span,
};
use crate::macros::{accessors, data_records};
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};
use std::{borrow::Cow, fmt, sync::Arc};
use thiserror::Error;

data_records! {
    [Clone] pub enum AssetBytes { Static(&'static [u8]), Shared(Arc<[u8]>) }
    [Clone] pub enum AssetStatus { Ready { bytes: AssetBytes, rev: u64 }, Pending, NotFound, Error(SmolStr) }
    [Clone, PartialEq, Eq] pub struct AssetDependency {
        pub uri: AssetUri, pub rev: u64, pub file_id: u32, pub namespace: SmolStr,
    }
    [Default] struct Load {
        blueprint: UiBlueprint, visiting: Vec<AssetUri>, snapshots: FxHashMap<AssetUri, (AssetStatus, FxHashSet<SmolStr>)>,
    }
}
/// A normalized, relative logical path supplied to an asset provider.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AssetUri(SmolStr);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("expected a relative asset path or `@package/path` with forward slashes and no `..`")]
pub struct InvalidAssetUri;
impl AssetUri {
    pub fn new(uri: &str) -> Result<Self, InvalidAssetUri> {
        let segments: Vec<_> = uri.split('/').filter(|s| !matches!(*s, "" | ".")).collect();
        let first = segments.first().ok_or(InvalidAssetUri)?;
        let invalid_char = |ch: char| matches!(ch, '\\' | ':') || ch.is_control();
        let invalid_segment = |&s: &&str| s == ".." || s.trim().is_empty();
        let invalid_package = |name: &str| {
            !uri.starts_with('@')
                || segments.len() < 2
                || matches!(name, "" | "." | "..")
                || name.contains(|ch: char| ch == '@' || ch.is_whitespace())
        };
        if uri.starts_with('/')
            || uri.contains(invalid_char)
            || segments.iter().any(invalid_segment)
            || first.strip_prefix('@').is_some_and(invalid_package)
        {
            return Err(InvalidAssetUri);
        }
        Ok(Self(segments.join("/").into()))
    }
    accessors! {
        pub fn as_str(&self) -> &str = self.0.as_str();
        /// Resolves a relative reference from this asset's directory. Package URIs are rooted.
        pub fn resolve(&self, reference: &Self) -> Self = match self.0.rsplit_once('/') {
            Some((dir, _)) if !reference.as_str().starts_with('@') => {
                Self(format_smolstr!("{dir}/{reference}"))
            }
            _ => reference.clone(),
        };
    }
}
impl fmt::Display for AssetUri {
    accessors! {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result = f.write_str(self.as_str());
    }
}
impl AsRef<[u8]> for AssetBytes {
    accessors! {
        fn as_ref(&self) -> &[u8] = match self { Self::Static(bytes) => bytes, Self::Shared(bytes) => bytes };
    }
}
pub trait AssetProvider {
    fn fetch(&mut self, uri: &str) -> AssetStatus;
    fn revision(&self, uri: &str) -> Option<u64>;
}

accessors! {
    /// Returns `None` while any dependency is pending.
    pub fn load_blueprint(provider: &mut dyn AssetProvider, uri: &AssetUri) -> Result<Option<UiBlueprint>, BlueprintError> = {
        let mut load = Load::default();
        let ready = load.visit(provider, uri, "", SourceSpan::default())?;
        Ok(ready.then_some(load.blueprint))
    };
}
impl Load {
    accessors! {
        fn visit(&mut self, provider: &mut dyn AssetProvider, uri: &AssetUri, namespace: &str,
            span: SourceSpan) -> Result<bool, BlueprintError> = {
            if self.visiting.contains(uri) {
                let cycle = self.visiting.iter().chain([uri]).map(AssetUri::as_str);
                let cycle = cycle.collect::<Vec<_>>().join(" -> ");
                return Err(invalid(span, format!("import cycle: {cycle}")));
            }
            let (status, namespaces) = self.snapshots.entry(uri.clone())
                .or_insert_with(|| (provider.fetch(uri.as_str()), FxHashSet::default()));
            let (bytes, rev) = match &*status {
                AssetStatus::Ready { bytes, rev } if namespaces.insert(namespace.into()) => {
                    (bytes.as_ref(), *rev)
                }
                AssetStatus::Ready { .. } => return Ok(true),
                AssetStatus::Pending => return Ok(false),
                AssetStatus::NotFound => return Err(invalid(span, format!("asset `{uri}` not found"))),
                AssetStatus::Error(message) => return Err(invalid(span, format!("{uri}: {message}"))),
            };
            let deps = &mut self.blueprint.dependencies;
            let file_id = u32::try_from(deps.len()).map_err(|_| invalid(span, "too many imports"))?;
            let source = std::str::from_utf8(bytes).map_err(|error| {
                let start = error.valid_up_to();
                let len = error.error_len().unwrap_or(bytes.len() - start);
                invalid(source_span(file_id, start, len), format!("{uri}: {error}"))
            })?;
            let parsed = parse_blueprint_with_file_id(source, file_id)
                .map_err(|error| invalid(error.span, format!("{uri}: {}", error.message)))?;
            deps.push(AssetDependency { uri: uri.clone(), rev, file_id, namespace: namespace.into() });
            self.visiting.push(uri.clone());
            let mut ready = true;
            for import in parsed.declarations("import") {
                let scope = import.text("as").map_or(Cow::Borrowed(namespace), |alias| {
                    self.blueprint.canonical_name(file_id, alias)
                });
                let target = uri.resolve(import.import_uri()?);
                ready &= self.visit(provider, &target, &scope, import.span)?;
            }
            self.visiting.pop();
            self.blueprint.declarations.extend(parsed.declarations);
            Ok(ready)
        };
    }
}
