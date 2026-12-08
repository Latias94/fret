use std::{
    ffi::OsString,
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
};

use crate::{
    CliResult, next, set_once,
    transaction::{Write, publish},
};

pub(super) const USAGE: &str = "Usage: fret init --template <app|studio|hud> [dir]
Create a standalone Cargo project and ui/main.fret in dir (the current directory by default).
The Rust starter loads and mounts the UI with the headless runtime.
Validate the UI with fret check ui/main.fret --builtin.";

const REPOSITORY: &str = "https://github.com/fret-ui/fret";
const REVISION: &str = "ee7d0f22fc060e2164d7f625a5f67d949966dabd";
const MAIN_RS: &str = include_str!("init/main.rs");

enum Template {
    App,
    Studio,
    Hud,
}

impl Template {
    fn parse(value: &OsString) -> CliResult<Self> {
        match value.to_str() {
            Some("app") => Ok(Self::App),
            Some("studio") => Ok(Self::Studio),
            Some("hud") => Ok(Self::Hud),
            _ => Err(format!("unknown template {value:?}; expected app, studio, or hud").into()),
        }
    }

    fn project(&self) -> (&'static str, &'static str) {
        match self {
            Self::App => ("fret-app", include_str!("init/app.fret")),
            Self::Studio => ("fret-studio", include_str!("init/studio.fret")),
            Self::Hud => ("fret-hud", include_str!("init/hud.fret")),
        }
    }
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut template = None;
    let mut destination = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--template") => set_once(
                &mut template,
                Template::parse(&next(&mut args, &arg)?)?,
                "--template",
            )?,
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut destination, PathBuf::from(arg), "destination")?,
        }
    }
    let template = template.ok_or(USAGE)?;
    let destination = destination.unwrap_or_else(|| PathBuf::from("."));
    scaffold(&template, &destination)?;
    println!(
        "Initialized {} in {}",
        template.project().0,
        destination.display()
    );
    Ok(true)
}

fn scaffold(template: &Template, destination: &Path) -> CliResult<()> {
    let destination = std::path::absolute(destination)?;
    let ancestor = destination
        .ancestors()
        .find(|path| path.is_dir())
        .ok_or_else(|| format!("{}: no existing parent directory", destination.display()))?;
    let root = ancestor.canonicalize()?;
    let project = root.join(destination.strip_prefix(ancestor)?);
    let (name, source) = template.project();
    let mut writes = Vec::new();
    for (name, after) in [
        ("Cargo.toml", manifest(name)?.into_bytes()),
        ("src/main.rs", MAIN_RS.replace("\r\n", "\n").into_bytes()),
        ("ui/main.fret", source.replace("\r\n", "\n").into_bytes()),
    ] {
        let path = project.join(name);
        match path.symlink_metadata() {
            Ok(_) => return Err(format!("{} already exists", path.display()).into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", path.display()).into()),
        }
        writes.push(Write {
            path,
            before: None,
            after,
        });
    }
    publish(&root, writes)
}

fn manifest(name: &str) -> Result<String, std::fmt::Error> {
    let rust_version = env!("CARGO_PKG_RUST_VERSION");
    let mut manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
         rust-version = \"{rust_version}\"\npublish = false\n\n[workspace]\n\n[dependencies]\n"
    );
    for name in ["fret-base", "fret-core", "fret-data", "fret-ui-assets"] {
        writeln!(
            manifest,
            "{name} = {{ git = \"{REPOSITORY}\", rev = \"{REVISION}\" }}"
        )?;
    }
    Ok(manifest)
}
