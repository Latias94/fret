use std::path::Path;

use fret_data::runtime::FretBundle;
use fret_tooling::project::{MemoryPackageFs, compile_project};

pub(crate) fn compile_bundle(source: &str) -> FretBundle {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "app/fret.toml",
        "[package]\nname = 'bundle_session'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text("app/src/main.fret", source);
    let compiled =
        compile_project(&fs, Path::new("app"), |path| path.display().to_string()).unwrap();
    let bytes = compiled
        .fretb
        .unwrap_or_else(|| panic!("{:?}", compiled.diagnostics));
    FretBundle::from_fretb(&bytes, &fret_loader::MountProfile::default()).unwrap()
}
