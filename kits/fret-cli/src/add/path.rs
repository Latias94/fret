use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use fret_data::asset::{AssetUri, PackageRoots};

use crate::CliResult;

pub(super) const MAX_ASSET_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn package_path(package: &str) -> CliResult<&str> {
    PackageRoots::new().insert(package)?;
    let name = package
        .strip_prefix('@')
        .filter(|name| name.contains('/'))
        .ok_or_else(|| format!("expected a scoped package ID, got {package:?}"))?;
    portable_path(name)?;
    Ok(name)
}

pub(super) fn portable_path(path: &str) -> CliResult<()> {
    let uri = AssetUri::new(path)?;
    if uri.as_str() != path
        || uri.scheme().is_some()
        || uri.package_id().is_some()
        || path
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        return Err(format!("expected a portable relative path, got {path:?}").into());
    }
    Ok(())
}

pub(super) fn relative_output(
    root: &Path,
    absolute_root: &Path,
    path: &Path,
    allow_root: bool,
) -> CliResult<String> {
    let outside = || format!("{} is outside the workspace", path.display());
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(outside().into());
    }
    let relative = if path.is_absolute() {
        path.strip_prefix(root)
            .or_else(|_| path.strip_prefix(absolute_root))
            .ok()
            .or_else(|| {
                // The OS may report a canonical working directory while the caller uses an
                // absolute alias for it. Resolve the root prefix and preserve its suffix.
                let alias = path.ancestors().find(|ancestor| {
                    ancestor
                        .canonicalize()
                        .is_ok_and(|candidate| candidate == root)
                })?;
                path.strip_prefix(alias).ok()
            })
            .ok_or_else(outside)?
    } else {
        path
    };
    let mut parts = Vec::new();
    for part in relative.components() {
        match part {
            Component::Normal(name) => {
                parts.push(name.to_str().ok_or("expected a UTF-8 output path")?);
            }
            Component::CurDir => {}
            _ => return Err(outside().into()),
        }
    }
    let name = parts.join("/");
    if !allow_root || !name.is_empty() {
        portable_path(&name)?;
    }
    Ok(name)
}

pub(super) fn join(dir: &str, path: &str) -> String {
    if dir.is_empty() {
        path.to_owned()
    } else {
        format!("{dir}/{path}")
    }
}

pub(super) fn existing_directory(root: &Path, name: &str) -> CliResult<PathBuf> {
    scoped_path(root, name, true)?
        .ok_or_else(|| format!("missing installed package directory {name:?}").into())
}

/// Inspect each component below a canonical directory, including the final path.
fn scoped_path(root: &Path, name: &str, directory: bool) -> CliResult<Option<PathBuf>> {
    portable_path(name)?;
    let mut path = root.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display()).into()),
        };
        let expected = if directory || parts.peek().is_some() {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        #[cfg(windows)]
        let expected = {
            use std::os::windows::fs::MetadataExt;
            const REPARSE_POINT: u32 = 0x400;
            expected && metadata.file_attributes() & REPARSE_POINT == 0
        };
        if !expected || metadata.file_type().is_symlink() || path.canonicalize()? != path {
            return Err(format!("{} is not a regular, in-scope path", path.display()).into());
        }
        if parts.peek().is_none() {
            return Ok(Some(path));
        }
    }
    Err("expected a file path".into())
}

pub(super) fn read_file(root: &Path, name: &str, limit: usize) -> CliResult<Option<Vec<u8>>> {
    let Some(path) = scoped_path(root, name, false)? else {
        return Ok(None);
    };
    if fs::symlink_metadata(&path)?.len() > limit as u64 {
        return Err(format!("{name} exceeds the {limit}-byte registry limit").into());
    }
    let bytes = crate::files::read_source(root, &path)?;
    if bytes.len() > limit {
        return Err(format!("{name} exceeds the {limit}-byte registry limit").into());
    }
    if scoped_path(root, name, false)?.is_none() {
        return Err(format!("{} disappeared while reading", path.display()).into());
    }
    Ok(Some(bytes))
}

pub(super) fn read_bounded(reader: impl Read, limit: usize, name: &str) -> CliResult<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(format!("{name} exceeds the {limit}-byte registry limit").into());
    }
    Ok(bytes)
}
