use std::{error::Error, fs, path::Path};

use fret_core::UiTree;
use fret_data::{DataStore, runtime::FretBundle};

fn main() -> Result<(), Box<dyn Error>> {
    // fret build src/main.fret --builtin -o ui.fretb
    let bytes = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("ui.fretb"))?;
    let bundle = FretBundle::from_fretb(&bytes, &Default::default())?;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let _mount = bundle.mount("Main", &mut tree, &mut store, Default::default())?;
    println!("Mounted Main from ui.fretb");
    Ok(())
}
