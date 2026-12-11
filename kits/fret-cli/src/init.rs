use std::{
    ffi::OsString,
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
};

use crate::{
    CliResult,
    files::PinnedDirectory,
    next, set_once,
    transaction::{Write, publish},
};

pub(super) const USAGE: &str = "Usage: fret init --template <app|studio|hud> [dir]
Create a standalone Cargo project with fret.toml and src/main.fret in dir (the current directory by default).
Build the UI with fret build src/main.fret --builtin -o ui.fretb, then mount it with cargo run.";

const REPOSITORY: &str = "https://github.com/fret-ui/fret";
const REVISION: &str = "5347724e25df07e4ec712cb97049de11090f9931";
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

    fn fret_manifest(&self) -> String {
        let name = self.project().0.replace('-', "_");
        let mut manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nrole = \"app\"\nfret = \">=1.0\"\nentry = \"src/main.fret\"\n"
        );
        manifest.push_str(match self {
            Self::App => "\n[dependencies]\n\"@fret_ui/app\" = \"1.0.0\"\n",
            Self::Studio => "\n[dependencies]\n\"@fret_ui/studio\" = \"1.0.0\"\n",
            Self::Hud => "",
        });
        manifest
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
    for dir in destination
        .ancestors()
        .filter(|dir| dir.join(".fret-transaction.json").is_file())
    {
        crate::transaction::recover(&PinnedDirectory::new(dir)?)?;
    }
    let ancestor = destination
        .ancestors()
        .find(|path| path.is_dir())
        .ok_or_else(|| format!("{}: no existing parent directory", destination.display()))?;
    let root = ancestor.canonicalize()?;
    let project = root.join(destination.strip_prefix(ancestor)?);
    let (name, source) = template.project();
    let mut writes = Vec::new();
    for (name, after) in [
        ("Cargo.toml", cargo_manifest(name)?.into_bytes()),
        ("fret.toml", template.fret_manifest().into_bytes()),
        ("src/main.rs", MAIN_RS.replace("\r\n", "\n").into_bytes()),
        ("src/main.fret", source.replace("\r\n", "\n").into_bytes()),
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

fn cargo_manifest(name: &str) -> Result<String, std::fmt::Error> {
    let rust_version = env!("CARGO_PKG_RUST_VERSION");
    let mut manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
         rust-version = \"{rust_version}\"\npublish = false\n\n[workspace]\n\n[dependencies]\n"
    );
    writeln!(
        manifest,
        "fret-core = {{ git = \"{REPOSITORY}\", rev = \"{REVISION}\" }}\n\
         fret-data = {{ git = \"{REPOSITORY}\", rev = \"{REVISION}\", default-features = false }}"
    )?;
    Ok(manifest)
}
