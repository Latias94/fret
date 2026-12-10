//! Syntax-only module loading for source interchange and localization extraction.

use std::collections::{BTreeMap, BTreeSet};

use fret_data::asset::{AssetProvider, AssetRef, AssetStatus, AssetUri, poll_asset};
use fret_tooling::{
    project::{PackageManifest, package_import, read_manifest},
    syntax::{
        self,
        ast::{self, AstNode},
        decode_string_literal,
    },
};

use super::{Error, invalid};

/// An authored module and the resolved target of each of its imports or re-exports.
#[derive(Debug)]
pub struct Module {
    pub syntax: ast::Module,
    pub imports: BTreeMap<String, AssetUri>,
}

pub(super) fn parse(source: &str, path: &str) -> Result<ast::Module, Error> {
    let parsed = syntax::parse(source);
    if let Some(diagnostic) = parsed.diagnostics().first() {
        return Err(invalid(
            &location(path, source, diagnostic.range.start),
            &diagnostic.message,
        ));
    }
    ast::Module::cast(parsed.root()).ok_or_else(|| invalid(path, "expected an @fret(1) module"))
}

/// Formats a source position using a one-based line and Unicode column.
pub fn location(path: &str, source: &str, start: u32) -> String {
    let (line, column) = position(source, start);
    format!("{path}:{line}:{column}")
}

pub(super) fn position(source: &str, start: u32) -> (usize, usize) {
    let before = source.get(..start as usize).unwrap_or_default();
    let line = before.bytes().filter(|&byte| byte == b'\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .count()
        + 1;
    (line, column)
}

fn import_paths(module: &ast::Module) -> impl Iterator<Item = String> + '_ {
    module
        .items()
        .filter_map(|item| {
            let node = item.syntax().clone();
            if let Some(import) = ast::Import::cast(node.clone()) {
                import.source()
            } else {
                ast::Reexport::cast(node)?.source()
            }
        })
        .filter_map(|token| decode_string_literal(token.text()))
}

pub(super) fn standalone(source: &str) -> Result<Module, Error> {
    let syntax = parse(source, "<source>")?;
    if let Some(path) = import_paths(&syntax).next() {
        return Err(invalid(
            &path,
            "unresolved import: use fret_to_dtcg_with_provider",
        ));
    }
    Ok(Module {
        syntax,
        imports: BTreeMap::new(),
    })
}

/// Reads the source closure without compiling any host bindings or localization catalogs.
/// Scoped packages are looked up through the provider's `fret.toml` and `[exports]`.
pub fn load_modules(
    provider: &mut dyn AssetProvider,
    entries: impl IntoIterator<Item = AssetUri>,
) -> Result<BTreeMap<AssetUri, Module>, Error> {
    let mut loader = Loader::new(provider);
    for uri in entries {
        let uri = loader.entry_target(uri)?;
        loader.load(uri)?;
    }
    Ok(loader.modules)
}

pub(super) fn load_entry(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
) -> Result<(AssetUri, BTreeMap<AssetUri, Module>), Error> {
    let mut loader = Loader::new(provider);
    let entry = loader.entry_target(uri.clone())?;
    loader.load(entry.clone())?;
    Ok((entry, loader.modules))
}

struct Loader<'a> {
    provider: &'a mut dyn AssetProvider,
    modules: BTreeMap<AssetUri, Module>,
    active: BTreeSet<AssetUri>,
    manifests: BTreeMap<String, PackageManifest>,
}

impl<'a> Loader<'a> {
    fn new(provider: &'a mut dyn AssetProvider) -> Self {
        Self {
            provider,
            modules: BTreeMap::new(),
            active: BTreeSet::new(),
            manifests: BTreeMap::new(),
        }
    }

    fn entry_target(&mut self, uri: AssetUri) -> Result<AssetUri, Error> {
        if uri.package_id().is_none() || uri.rel_path().starts_with("src/") {
            return Ok(uri);
        }
        self.resolve(&uri, uri.as_str())
    }

    fn load(&mut self, uri: AssetUri) -> Result<(), Error> {
        if self.modules.contains_key(&uri) {
            return Ok(());
        }
        if !self.active.insert(uri.clone()) {
            return Err(invalid(uri.as_str(), "cyclic source import"));
        }
        if self.active.len() + self.modules.len() > 256 {
            return Err(invalid(uri.as_str(), "source file limit exceeded"));
        }

        let syntax = parse(&self.read(&uri)?, uri.as_str())?;
        let mut imports = BTreeMap::new();
        for path in import_paths(&syntax) {
            let target = self.resolve(&uri, &path)?;
            self.load(target.clone())?;
            imports.insert(path, target);
        }
        self.active.remove(&uri);
        self.modules.insert(uri, Module { syntax, imports });
        Ok(())
    }

    fn read(&mut self, uri: &AssetUri) -> Result<String, Error> {
        match poll_asset(self.provider, uri) {
            AssetStatus::Ready { bytes, .. } => std::str::from_utf8(bytes.as_ref())
                .map(str::to_owned)
                .map_err(|error| invalid(uri.as_str(), error.to_string())),
            AssetStatus::Pending => Err(invalid(uri.as_str(), format!("pending assets: {uri}"))),
            AssetStatus::NotFound => Err(invalid(uri.as_str(), "source asset is missing")),
            AssetStatus::Error(error) => Err(invalid(uri.as_str(), error.to_string())),
        }
    }

    fn resolve(&mut self, from: &AssetUri, path: &str) -> Result<AssetUri, Error> {
        if path.starts_with("./") || path.starts_with("../") {
            let target = AssetRef::new(path)
                .and_then(|reference| self.provider.package_roots().resolve_ref(from, &reference));
            return target
                .ok()
                .filter(|target| {
                    !from.rel_path().starts_with("src/") || target.rel_path().starts_with("src/")
                })
                .ok_or_else(|| {
                    invalid(from.as_str(), format!("invalid relative import `{path}`"))
                });
        }

        let (package, key) = package_import(path)
            .ok_or_else(|| invalid(from.as_str(), format!("invalid package import `{path}`")))?;
        let target = self
            .manifest(package)?
            .exports
            .get(&key)
            .filter(|target| target.starts_with("src/"))
            .ok_or_else(|| invalid(from.as_str(), format!("`{path}` is missing from [exports]")))?;
        AssetUri::new(&format!("{package}/{target}"))
            .map_err(|error| invalid(from.as_str(), error.to_string()))
    }

    fn manifest(&mut self, package: &str) -> Result<&PackageManifest, Error> {
        if !self.manifests.contains_key(package) {
            let path = format!("{package}/fret.toml");
            let uri = AssetUri::new(&path).map_err(|error| invalid(&path, error.to_string()))?;
            let source = self.read(&uri)?;
            let manifest = read_manifest(&source).map_err(|error| invalid(&path, error))?;
            if manifest.name != package {
                return Err(invalid(
                    &path,
                    format!("expected [package] name `{package}`"),
                ));
            }
            self.manifests.insert(package.to_owned(), manifest);
        }
        Ok(&self.manifests[package])
    }
}
