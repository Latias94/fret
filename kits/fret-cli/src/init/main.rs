use std::{error::Error, io};

use fret_base::BaseRuntime;
use fret_core::UiTree;
use fret_data::DataStore;
use fret_data::asset::{
    AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider, load_blueprint,
};
use fret_ui_assets::BuiltinAssetProvider;

fn main() -> Result<(), Box<dyn Error>> {
    let entry = AssetUri::new("main.fret")?;
    let mut files = MemoryAssetProvider::default();
    files.insert(
        entry.as_str(),
        AssetBytes::Static(include_bytes!("../ui/main.fret")),
    )?;
    let mut assets = CompositeAssetProvider::new(files, BuiltinAssetProvider::new())?;
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &entry)? else {
        return Err(io::Error::other("main.fret is not ready").into());
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let _mount = controls.mount(&mut tree, &mut store, blueprint, "Main", Default::default())?;
    println!("Mounted Main from ui/main.fret");
    Ok(())
}
