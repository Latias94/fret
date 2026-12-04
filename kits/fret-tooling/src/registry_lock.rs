use std::collections::BTreeMap;

use fret_data::asset::{AssetUri, PackageRootError, PackageRoots};
use serde::Deserialize;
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
    if lock.schema_version != FRET_LOCK_SCHEMA_VERSION {
        return Err(LockReadError::SchemaVersion(lock.schema_version));
    }
    let mut roots = PackageRoots::new();
    let mut packages = lock.packages;
    for (package, directory) in &mut packages {
        roots.insert(package)?;
        *directory = normalize_relative_path(directory)?;
    }
    Ok(packages)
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
