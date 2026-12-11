use std::{
    fs, io,
    path::{Path, PathBuf},
};

use fret_data::UiBlueprint;

pub(super) fn repository() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

pub(super) fn registries_dir() -> PathBuf {
    std::env::var_os("FRET_REGISTRIES_DIR")
        .map_or_else(|| repository().join("registries"), PathBuf::from)
}

pub(super) fn read_package(
    directory: &Path,
    mounted_at: &str,
    files: &mut Vec<(String, Vec<u8>)>,
) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = format!("{mounted_at}/{}", entry.file_name().to_string_lossy());
        if kind.is_dir() {
            read_package(&entry.path(), &path, files)?;
        } else if kind.is_file() {
            files.push((path, fs::read(entry.path())?));
        }
    }
    Ok(())
}

pub(super) fn compile(
    entry: &str,
    modules: &[(&str, &str)],
    registries: &[(&str, &str)],
) -> Result<UiBlueprint, Box<dyn std::error::Error>> {
    compile_with_sources(entry, modules, registries, |_| Ok(()))
}

pub(super) fn compile_with_sources(
    entry: &str,
    modules: &[(&str, &str)],
    registries: &[(&str, &str)],
    project: impl FnOnce(&mut [(String, Vec<u8>)]) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<UiBlueprint, Box<dyn std::error::Error>> {
    let mut manifest = format!(
        "[package]\nname = \"host_example\"\nversion = \"1.0.0\"\nrole = \"app\"\nentry = \"src/{entry}\"\n\n[dependencies]\n"
    );
    for (id, directory) in registries {
        use std::fmt::Write;
        writeln!(
            manifest,
            "\"@fret_ui/{id}\" = {{ path = \"../registries/{directory}\" }}"
        )?;
    }
    let mut files = vec![("host-example/fret.toml".into(), manifest.into_bytes())];
    files.extend(modules.iter().map(|(path, source)| {
        (
            format!("host-example/src/{path}"),
            source.as_bytes().to_vec(),
        )
    }));
    let root = registries_dir();
    for directory in [
        "fret-ui-app",
        "fret-ui-studio",
        "fret-ui-icons",
        "fret-ui-game",
        "recipes/hud",
        "stories",
    ] {
        if directory == "fret-ui-icons"
            || registries
                .iter()
                .any(|(_, dependency)| *dependency == "stories" || *dependency == directory)
        {
            read_package(
                &root.join(directory),
                &format!("registries/{directory}"),
                &mut files,
            )?;
        }
    }
    project(&mut files)?;
    Ok(UiBlueprint::from_package_files("host-example", files)?)
}
