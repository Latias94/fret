//! Logical asset names and synchronous provider polling for `.fret` imports.

use std::{fmt, sync::Arc};

use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::blueprint::{BlueprintError, SourceSpan, UiBlueprint, parse_blueprint_with_file_id};

/// A normalized, relative logical path supplied to an asset provider.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AssetUri(SmolStr);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("expected a relative, forward-slash asset path without `..` segments")]
pub struct InvalidAssetUri;

impl AssetUri {
    pub fn new(uri: &str) -> Result<Self, InvalidAssetUri> {
        if uri.starts_with('/') || uri.contains(['\\', ':']) || uri.chars().any(char::is_control) {
            return Err(InvalidAssetUri);
        }
        let segments: Vec<_> = uri.split('/').filter(|s| !matches!(*s, "" | ".")).collect();
        if segments.is_empty()
            || segments.contains(&"..")
            || segments[0].starts_with('@') && (segments[0].len() < 2 || segments.len() < 2)
        {
            return Err(InvalidAssetUri);
        }
        Ok(Self(SmolStr::from(segments.join("/"))))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Resolves a relative reference from this asset's directory. Package URIs are rooted.
    pub fn resolve(&self, reference: &Self) -> Self {
        if reference.as_str().starts_with('@') {
            return reference.clone();
        }
        match self.as_str().rsplit_once('/') {
            Some((directory, _)) => Self(format_smolstr!("{directory}/{reference}")),
            None => reference.clone(),
        }
    }
}

impl fmt::Display for AssetUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone)]
pub enum AssetBytes {
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
}

impl AsRef<[u8]> for AssetBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Static(bytes) => bytes,
            Self::Shared(bytes) => bytes,
        }
    }
}

#[derive(Debug, Clone)]
pub enum AssetStatus {
    Ready { bytes: AssetBytes, rev: u64 },
    Pending,
    NotFound,
    Error(SmolStr),
}

pub trait AssetProvider {
    fn fetch(&mut self, uri: &str) -> AssetStatus;
    fn revision(&self, uri: &str) -> Option<u64>;
}

/// Links AST spans to the fetched asset revision and its import namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetDependency {
    pub uri: AssetUri,
    pub rev: u64,
    pub file_id: u32,
    pub namespace: SmolStr,
}

/// Polls the root and its imports. Returns `None` while any dependency is pending.
pub fn load_blueprint(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
) -> Result<Option<UiBlueprint>, BlueprintError> {
    let mut load = Load {
        provider,
        blueprint: UiBlueprint::default(),
        visiting: Vec::new(),
        seen: FxHashSet::default(),
        snapshots: FxHashMap::default(),
    };
    let ready = load.visit(uri, SmolStr::default(), SourceSpan::default())?;
    Ok(ready.then_some(load.blueprint))
}

struct Load<'a> {
    provider: &'a mut dyn AssetProvider,
    blueprint: UiBlueprint,
    visiting: Vec<AssetUri>,
    seen: FxHashSet<(AssetUri, SmolStr)>,
    snapshots: FxHashMap<AssetUri, AssetStatus>,
}

impl Load<'_> {
    fn visit(
        &mut self,
        uri: &AssetUri,
        namespace: SmolStr,
        reference: SourceSpan,
    ) -> Result<bool, BlueprintError> {
        let invalid = |message| BlueprintError::invalid(reference, message);
        if self.visiting.contains(uri) {
            let cycle = self.visiting.iter().chain([uri]).map(AssetUri::as_str);
            let cycle = cycle.collect::<Vec<_>>().join(" -> ");
            return Err(invalid(format!("import cycle: {cycle}")));
        }
        if !self.seen.insert((uri.clone(), namespace.clone())) {
            return Ok(true);
        }
        let status = self
            .snapshots
            .entry(uri.clone())
            .or_insert_with(|| self.provider.fetch(uri.as_str()));
        let (bytes, rev) = match &*status {
            AssetStatus::Ready { bytes, rev } => (bytes.as_ref(), *rev),
            AssetStatus::Pending => return Ok(false),
            AssetStatus::NotFound => return Err(invalid(format!("asset `{uri}` not found"))),
            AssetStatus::Error(message) => return Err(invalid(format!("{uri}: {message}"))),
        };
        let file_id = u32::try_from(self.blueprint.dependencies.len())
            .map_err(|_| invalid("too many imported sources".into()))?;
        let source = std::str::from_utf8(bytes).map_err(|error| {
            let start = error.valid_up_to();
            let len = error.error_len().unwrap_or(bytes.len() - start);
            BlueprintError::invalid(
                SourceSpan::new(file_id, start, len),
                format!("{uri}: {error}"),
            )
        })?;
        let parsed = parse_blueprint_with_file_id(source, file_id).map_err(|error| {
            BlueprintError::invalid(error.span(), format!("{uri}: {}", error.message()))
        })?;
        self.blueprint.dependencies.push(AssetDependency {
            uri: uri.clone(),
            rev,
            file_id,
            namespace: namespace.clone(),
        });
        self.visiting.push(uri.clone());
        for import in &parsed.imports {
            let scope = match &import.alias {
                Some(alias) if !namespace.is_empty() => format_smolstr!("{namespace}::{alias}"),
                Some(alias) => alias.clone(),
                None => namespace.clone(),
            };
            if !self.visit(&uri.resolve(&import.uri), scope, import.span)? {
                return Ok(false);
            }
        }
        self.visiting.pop();
        self.blueprint.append(parsed, &namespace);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Provider(Option<&'static str>);

    impl AssetProvider for Provider {
        fn fetch(&mut self, uri: &str) -> AssetStatus {
            let (source, rev) = match uri {
                "ui/root.fret" => (r#"import "./lib.fret" as=lib"#, 1),
                "ui/lib.fret" => (r#"import "card.fret" as=sub"#, 2),
                "ui/card.fret" => match self.0 {
                    Some(source) => (source, 3),
                    None => return AssetStatus::Pending,
                },
                _ => return AssetStatus::NotFound,
            };
            let bytes = AssetBytes::Static(source.as_bytes());
            AssetStatus::Ready { bytes, rev }
        }
        fn revision(&self, _: &str) -> Option<u64> {
            None
        }
    }

    #[test]
    fn polls_imports_tracks_revisions_and_detects_cycles() {
        let mut provider = Provider(None);
        let root = AssetUri::new("ui/./root.fret").unwrap();
        assert!(load_blueprint(&mut provider, &root).unwrap().is_none());
        provider.0 = Some(concat!(
            "style \".card:hover\" { width $size; }\n",
            "tokens { size (pct)50; }\n",
            "template Card { box class=card; }",
        ));
        let ui = load_blueprint(&mut provider, &root).unwrap().unwrap();
        let revisions: Vec<_> = ui.dependencies.iter().map(|dep| dep.rev).collect();
        assert_eq!(revisions, [1, 2, 3]);
        assert_eq!(ui.templates[0].name, "lib::sub::Card");
        assert_eq!(ui.tokens[0].children[0].tag, "size");
        let style = &ui.styles[0];
        assert_eq!(style.selector, ".card:hover");
        let token = ui.canonical_token(style.span.file_id, "$size");
        assert_eq!(token, "$lib::sub::size");
        provider.0 = Some(r#"import "root.fret""#);
        let error = load_blueprint(&mut provider, &root).unwrap_err();
        assert_eq!(error.span().file_id, 2);
        assert!(error.message().contains("import cycle"));
        assert!(AssetUri::new("a/../b.fret").is_err());
        let packaged = AssetUri::new("@ui/./card.fret").unwrap();
        assert_eq!(root.resolve(&packaged).as_str(), "@ui/card.fret");
    }
}
