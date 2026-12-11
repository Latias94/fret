use std::path::Path;

use fret_data::asset::AssetUri;
use fret_tooling::project::{EmbeddedPackages, ProjectCompilation};
use fret_ui_assets::BuiltinAssetProvider;

use crate::CliResult;

pub(crate) fn packages(parent: &Path) -> Result<EmbeddedPackages, String> {
    let mut provider = BuiltinAssetProvider::new();
    let paths: Vec<_> = provider
        .manifest()
        .packages
        .iter()
        .flat_map(|package| package.assets.iter().map(|asset| asset.uri.clone()))
        .collect();
    EmbeddedPackages::new(parent, &mut provider, paths.iter().map(String::as_str))
}

pub(super) fn compile(
    uri: &AssetUri,
    overlay: impl Fn(&AssetUri) -> Option<Vec<u8>>,
) -> CliResult<Option<ProjectCompilation>> {
    let parent = Path::new("registry");
    Ok(packages(parent)?.compile_entry(uri, overlay)?)
}
