use std::collections::BTreeMap;

use fret_data::asset::{AssetUri, PackageRootError, PackageRoots};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const FRET_LOCK_FILE: &str = "fret-lock.json";
pub const FRET_LOCK_SCHEMA_VERSION: u32 = 1;

#[derive(Deserialize)]
struct PackageMappings {
    schema_version: u32,
    packages: BTreeMap<String, String>,
}

/// Reads the package mappings of a schema-v1 lockfile. Install records are optional and ignored.
pub fn read_package_mappings(bytes: &[u8]) -> Result<BTreeMap<String, String>, LockReadError> {
    let lock: PackageMappings = serde_json::from_slice(bytes)?;
    checked_mappings(lock.schema_version, lock.packages)
}

fn checked_mappings(
    schema_version: u32,
    mut packages: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, LockReadError> {
    if schema_version != FRET_LOCK_SCHEMA_VERSION {
        return Err(LockReadError::SchemaVersion(schema_version));
    }
    let mut roots = PackageRoots::new();
    for (package, directory) in &mut packages {
        roots.insert(package)?;
        *directory = normalize_relative_path(directory)?;
    }
    Ok(packages)
}

/// Reads optional, SHA-256-addressed import projection references from a v1 lockfile.
pub fn read_projection_hashes(bytes: &[u8]) -> Result<BTreeMap<String, String>, LockReadError> {
    Ok(ProjectionLock::read(bytes)?.install_projections)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ProjectionLock {
    schema_version: u32,
    pub packages: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub install_projections: BTreeMap<String, String>,
    #[serde(flatten)]
    other: BTreeMap<String, serde_json::Value>,
}

impl ProjectionLock {
    pub fn read(bytes: &[u8]) -> Result<Self, LockReadError> {
        let lock: Self = serde_json::from_slice(bytes)?;
        checked_mappings(lock.schema_version, lock.packages.clone())?;
        for (package, digest) in &lock.install_projections {
            if !valid_sha256(digest)
                || !lock
                    .packages
                    .get(package)
                    .is_some_and(|path| validate_relative_path(path).is_ok())
            {
                return Err(LockReadError::Projection(package.clone()));
            }
        }
        Ok(lock)
    }

    pub fn bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

/// Checks a canonical SHA-256 object address before it is used as a filename.
pub fn valid_sha256(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum LockReadError {
    #[error("invalid registry lock JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported registry lock schema_version {0}")]
    SchemaVersion(u32),
    #[error(transparent)]
    Package(#[from] PackageRootError),
    #[error(transparent)]
    Path(#[from] InvalidRelativePath),
    #[error("invalid install projection reference for {0}")]
    Projection(String),
}

#[derive(Debug, Error)]
#[error("expected a portable relative path, got {0:?}")]
pub struct InvalidRelativePath(String);

/// Checks that a path is a nonempty, canonical workspace-relative name on all hosts.
pub fn validate_relative_path(path: &str) -> Result<(), InvalidRelativePath> {
    if normalize_relative_path(path)? != path {
        return Err(InvalidRelativePath(path.to_owned()));
    }
    Ok(())
}

fn normalize_relative_path(path: &str) -> Result<String, InvalidRelativePath> {
    let invalid = || InvalidRelativePath(path.to_owned());
    let uri = AssetUri::new(path).map_err(|_| invalid())?;
    if uri.scheme().is_some()
        || uri.as_str().starts_with('@')
        || uri
            .as_str()
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        return Err(invalid());
    }
    Ok(uri.as_str().to_owned())
}
