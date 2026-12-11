use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use fret_tooling::project::{ProjectCompilation, ProjectFiles, compile_project};

use super::{PinnedDirectory, disk_origin, read_source};

/// Compiles a registry package against the exact generations named by the install lock.
/// The staged package supplies its entire tree, including removals.
pub(crate) fn compile<'a>(
    package: &str,
    directories: impl IntoIterator<Item = (&'a str, &'a PinnedDirectory)>,
    staged: Option<&BTreeMap<String, Vec<u8>>>,
) -> Option<ProjectCompilation> {
    compile_with_overlay(package, directories, staged, |_| None)
}

pub(super) fn compile_with_overlay<'a>(
    package: &str,
    directories: impl IntoIterator<Item = (&'a str, &'a PinnedDirectory)>,
    staged: Option<&BTreeMap<String, Vec<u8>>>,
    overlay: impl Fn(&str) -> Option<Vec<u8>>,
) -> Option<ProjectCompilation> {
    let root = Path::new(package.strip_prefix('@')?);
    let directories: Vec<_> = directories.into_iter().collect();
    let installed = |path: &Path| {
        directories.iter().find_map(|(name, directory)| {
            let relative = path.strip_prefix(name.strip_prefix('@')?).ok()?;
            Some((*directory, directory.path().join(relative)))
        })
    };
    let uri = |path: &Path| {
        format!(
            "@{}",
            path.to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
        )
    };
    let fs = ProjectFiles::new(
        |path: &Path| {
            if let Some(staged) = staged
                && let Ok(relative) = path.strip_prefix(root)
            {
                return staged.get(relative.to_str()?).cloned();
            }
            let name = uri(path);
            let (directory, path) = installed(path)?;
            directory.verify().ok()?;
            if path.canonicalize().ok()? != path {
                return None;
            }
            overlay(&name).or_else(|| read_source(directory.path(), &path).ok())
        },
        |path: &Path| {
            if let Some(staged) = staged
                && let Ok(relative) = path.strip_prefix(root)
            {
                let names = staged
                    .keys()
                    .filter_map(|path| {
                        let path = Path::new(path).strip_prefix(relative).ok()?;
                        Some(path.iter().next()?.to_str()?.to_owned())
                    })
                    .collect::<BTreeSet<_>>();
                return Some(names.into_iter().collect());
            }
            let (directory, path) = installed(path)?;
            directory.verify().ok()?;
            if path.canonicalize().ok()? != path {
                return None;
            }
            Some(
                fs::read_dir(path)
                    .ok()?
                    .filter_map(|file| file.ok()?.file_name().into_string().ok())
                    .collect(),
            )
        },
        |path: &Path| {
            !(staged.is_some() && path.starts_with(root))
                && installed(path)
                    .is_some_and(|(_, disk)| disk.canonicalize().is_ok_and(|path| path != disk))
        },
    );
    let mut project = compile_project(&fs, root, uri)?;
    let origins = project
        .input_files()
        .filter_map(|(path, _)| {
            let (_, disk) = installed(&path)?;
            Some((path, disk_origin(&disk)))
        })
        .collect();
    project.set_input_origins(origins);
    Some(project)
}
