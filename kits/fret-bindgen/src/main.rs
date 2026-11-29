use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use fret_bindgen::{Options, generate_with_provider};
use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri};

const USAGE: &str = "Usage: fret-bindgen <entry.fret> [-o <bindings.rs>] \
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
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        let overrides = match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("-o" | "--output") => {
                if output.is_some() {
                    return Err("expected a single output file".into());
                }
                output = Some(PathBuf::from(args.next().ok_or("expected an output file")?));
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
        let pair = args
            .next()
            .and_then(|value| value.into_string().ok())
            .ok_or("expected a UTF-8 name=value override")?;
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
    let file = input
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("expected a UTF-8 input file name")?;
    let uri = AssetUri::new(file)?;
    let mut provider = Files(input.parent().unwrap_or_else(|| Path::new("")));
    let source = generate_with_provider(&mut provider, &uri, &options)?
        .ok_or("waiting for an imported asset")?;
    match output {
        Some(file) => fs::write(file, source)?,
        None => io::stdout().lock().write_all(source.as_bytes())?,
    }
    Ok(())
}

struct Files<'a>(&'a Path);

impl AssetProvider for Files<'_> {
    fn fetch(&mut self, uri: &str) -> AssetStatus {
        match fs::read(self.0.join(uri)) {
            Ok(bytes) => AssetStatus::Ready {
                bytes: AssetBytes::Shared(bytes.into()),
                rev: 0,
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => AssetStatus::NotFound,
            Err(error) => AssetStatus::Error(error.to_string().into()),
        }
    }

    fn revision(&self, _uri: &str) -> Option<u64> {
        None
    }
}
