use std::{
    collections::BTreeSet,
    ops::Bound::{Included, Unbounded},
};

use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use super::{
    AssetRef, AssetUri, InvalidAssetUri, forbidden_path_char, normalize_uri, portable_segment,
};

/// Logical package roots shared by all asset consumers of a provider.
///
/// Scopes with registered `@org/pkg` roots resolve only to registered packages in that
/// scope. Other package-qualified paths use their first segment as a legacy `@kit` root.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PackageRoots {
    roots: BTreeSet<SmolStr>,
    libraries: BTreeSet<SmolStr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum PackageRootError {
    #[error("invalid package root `{0}`: expected `@kit` or `@org/pkg`")]
    Invalid(SmolStr),
    #[error("package root `{package}` overlaps `{existing}`")]
    Overlap { package: SmolStr, existing: SmolStr },
}

impl PackageRoots {
    pub const fn new() -> Self {
        Self {
            roots: BTreeSet::new(),
            libraries: BTreeSet::new(),
        }
    }

    /// Registers a package root. Registering the same root again is idempotent.
    pub fn insert(&mut self, package: &str) -> Result<(), PackageRootError> {
        let scope = package_scope(package)?;
        let overlap = match scope {
            Some(scope) => self.roots.get(scope),
            None => self.scoped_package(package),
        };
        if let Some(existing) = overlap {
            return Err(PackageRootError::Overlap {
                package: package.into(),
                existing: existing.clone(),
            });
        }
        self.roots.insert(package.into());
        Ok(())
    }

    /// Registers a package root whose manifest declares `role = "library"`.
    pub fn insert_library(&mut self, package: &str) -> Result<(), PackageRootError> {
        self.insert(package)?;
        self.libraries.insert(package.into());
        Ok(())
    }

    /// Whether this registered root has the library role.
    pub fn is_library(&self, package: &str) -> bool {
        self.libraries.contains(package)
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.roots.iter().map(SmolStr::as_str)
    }

    /// Normalizes an asset name and determines its package and package-relative path.
    pub fn resolve(&self, uri: &str) -> Result<AssetUri, InvalidAssetUri> {
        self.resolve_normalized(normalize_uri(uri, false)?)
    }

    /// Resolves a reference from its declaring file using this table's package boundaries.
    pub fn resolve_ref(
        &self,
        base: &AssetUri,
        reference: &AssetRef,
    ) -> Result<AssetUri, InvalidAssetUri> {
        if reference.is_rooted() {
            return self.resolve_normalized(reference.0.clone());
        }
        self.canonicalize(base)?.resolve(reference)
    }

    pub(super) fn canonicalize(&self, uri: &AssetUri) -> Result<AssetUri, InvalidAssetUri> {
        let resolved = self.resolve_normalized(uri.path.clone())?;
        if resolved.package_end < uri.package_end {
            return Err(InvalidAssetUri);
        }
        Ok(resolved)
    }

    fn resolve_normalized(&self, path: SmolStr) -> Result<AssetUri, InvalidAssetUri> {
        let mut package_end = 0;
        if path.starts_with('@') {
            let (scope, rest) = path.split_once('/').ok_or(InvalidAssetUri)?;
            package_end = scope.len();
            if self.scoped_package(scope).is_some() {
                let (package, _) = rest.split_once('/').ok_or(InvalidAssetUri)?;
                package_end += 1 + package.len();
                if !self.roots.contains(&path[..package_end]) {
                    return Err(InvalidAssetUri);
                }
            }
        }
        Ok(AssetUri { path, package_end })
    }

    fn scoped_package(&self, scope: &str) -> Option<&SmolStr> {
        let prefix = format_smolstr!("{scope}/");
        self.roots
            .range::<str, _>((Included(prefix.as_str()), Unbounded))
            .next()
            .filter(|package| package.starts_with(prefix.as_str()))
    }
}

fn package_scope(package: &str) -> Result<Option<&str>, PackageRootError> {
    let invalid = || PackageRootError::Invalid(package.into());
    let name = package.strip_prefix('@').ok_or_else(invalid)?;
    let (first, second) = name
        .split_once('/')
        .map_or((name, None), |(org, pkg)| (org, Some(pkg)));
    if std::iter::once(first).chain(second).any(|part| {
        part.contains(|ch: char| {
            matches!(ch, '@' | '/') || forbidden_path_char(ch) || ch.is_whitespace()
        }) || !portable_segment(part)
    }) {
        return Err(invalid());
    }
    Ok(second.map(|_| &package[..first.len() + 1]))
}

pub(super) static EMPTY_PACKAGE_ROOTS: PackageRoots = PackageRoots::new();
