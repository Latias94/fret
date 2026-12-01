use std::{
    collections::BTreeMap,
    env,
    error::Error,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    process::ExitCode,
};

use fret_bindgen::{Options, generate_with_provider};
use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri};

const USAGE: &str = "Usage: fret-bindgen <source.fret> [-o <bindings.rs>] [--root <dir>] \
[--package <@pkg=dir>]... [--entry <template>] [--module <identifier>] \
[--path-type <path=RustType>] [--path-name <path=identifier>] [--action-name <action=identifier>]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fret-bindgen: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let mut input = None;
    let mut output = None;
    let mut root = None;
    let mut packages = BTreeMap::new();
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        let mut next = || {
            args.next()
                .ok_or_else(|| format!("expected a value after {arg:?}"))
        };
        let overrides = match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("-o" | "--output") => {
                set_once(&mut output, PathBuf::from(next()?), "--output")?;
                continue;
            }
            Some("--root") => {
                set_once(&mut root, PathBuf::from(next()?), "--root")?;
                continue;
            }
            Some("--package") => {
                let pair = utf8(next()?)?;
                let (name, dir) = pair
                    .split_once('=')
                    .ok_or("expected --package @pkg=<dir>")?;
                if !name.starts_with('@') || name.contains('/') || dir.is_empty() {
                    return Err("expected --package @pkg=<dir>".into());
                }
                AssetUri::new(&format!("{name}/source.fret"))?;
                if packages
                    .insert(name.to_owned(), PathBuf::from(dir))
                    .is_some()
                {
                    return Err(format!("duplicate package {name:?}").into());
                }
                continue;
            }
            Some("--entry") => {
                set_once(&mut options.entry, utf8(next()?)?, "--entry")?;
                continue;
            }
            Some("--module") => {
                set_once(&mut options.module, utf8(next()?)?, "--module")?;
                continue;
            }
            Some("--path-type") => &mut options.path_types,
            Some("--path-name") => &mut options.path_names,
            Some("--action-name") => &mut options.action_names,
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => {
                if input.replace(PathBuf::from(arg)).is_some() {
                    return Err("expected a single input file".into());
                }
                continue;
            }
        };
        let pair = utf8(next()?)?;
        let (name, value) = pair
            .split_once('=')
            .ok_or("expected a name=value override")?;
        if overrides
            .insert(name.to_owned(), value.to_owned())
            .is_some()
        {
            return Err(format!("duplicate override for {name:?}").into());
        }
    }

    let input = input.ok_or(USAGE)?;
    let (root, uri) = source_uri(root.as_deref(), &input)?;
    for dir in packages.values_mut() {
        *dir = directory(dir)?;
    }
    let mut provider = Files { root, packages };
    let generated = generate_with_provider(&mut provider, &uri, &options)?
        .ok_or("waiting for an imported asset")?;
    match output {
        Some(file) => fs::write(file, generated.code)?,
        None => io::stdout().lock().write_all(generated.code.as_bytes())?,
    }
    Ok(())
}

fn utf8(value: OsString) -> Result<String, Box<dyn Error>> {
    value
        .into_string()
        .map_err(|_| "expected a UTF-8 argument".into())
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("duplicate {flag}"));
    }
    *slot = Some(value);
    Ok(())
}

fn directory(path: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let dir = path
        .canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", path.display()).into());
    }
    Ok(dir)
}

fn source_uri(root: Option<&Path>, input: &Path) -> Result<(PathBuf, AssetUri), Box<dyn Error>> {
    if let Some(root) = root {
        let root = directory(root)?;
        let uri = if input.is_absolute() {
            let path = input
                .canonicalize()
                .map_err(|error| format!("{}: {error}", input.display()))?;
            logical_uri(
                path.strip_prefix(&root)
                    .map_err(|_| "absolute source is outside --root")?,
            )?
        } else {
            logical_uri(input)?
        };
        return Ok((root, uri));
    }
    if input.to_str().is_some_and(|path| path.starts_with('@')) {
        return Ok((directory(Path::new("."))?, logical_uri(input)?));
    }
    let file = input
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("expected a UTF-8 source file name")?;
    let dir = input
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok((directory(dir)?, AssetUri::new(file)?))
}

fn logical_uri(path: &Path) -> Result<AssetUri, Box<dyn Error>> {
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(part) => {
                parts.push(part.to_str().ok_or("expected a UTF-8 source path")?)
            }
            Component::CurDir => {}
            _ => return Err("expected a source path relative to its root".into()),
        }
    }
    Ok(AssetUri::new(&parts.join("/"))?)
}

struct Files {
    root: PathBuf,
    packages: BTreeMap<String, PathBuf>,
}

impl AssetProvider for Files {
    fn fetch(&mut self, uri: &str) -> AssetStatus {
        let (base, relative) =
            if let Some((name, relative)) = uri.split_once('/').filter(|_| uri.starts_with('@')) {
                let Some(base) = self.packages.get(name) else {
                    return AssetStatus::Error(
                        format!("no directory mapped for package {name:?}").into(),
                    );
                };
                (base, relative)
            } else {
                (&self.root, uri)
            };
        let result = base.join(relative).canonicalize().and_then(|path| {
            if !path.starts_with(base) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "source is outside its mapped directory",
                ));
            }
            fs::read(path)
        });
        match result {
            Ok(bytes) => AssetStatus::Ready {
                bytes: AssetBytes::Shared(bytes.into()),
                rev: 0,
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => AssetStatus::NotFound,
            Err(error) => AssetStatus::Error(format!("{uri}: {error}").into()),
        }
    }

    fn revision(&self, _uri: &str) -> Option<u64> {
        None
    }
}
