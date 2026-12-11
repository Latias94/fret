#![allow(
    dead_code,
    reason = "Shared by integration test binaries with different entry points"
)]

use std::{path::Path, sync::OnceLock};

use fret_core::NodeId;
use fret_data::{
    UiBlueprint,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri},
};
use fret_test::{FretTester, matrix::MemoryFixtureAssets};
use fret_tooling::project::{EmbeddedPackages, ProjectCompilation};
use fret_ui_assets::BuiltinAssetProvider;

pub fn packages() -> &'static EmbeddedPackages {
    static PACKAGES: OnceLock<EmbeddedPackages> = OnceLock::new();
    PACKAGES.get_or_init(|| {
        let mut provider = BuiltinAssetProvider::new();
        let paths = provider
            .manifest()
            .packages
            .iter()
            .flat_map(|package| &package.assets)
            .map(|entry| entry.uri.as_str());
        EmbeddedPackages::new(Path::new("registry"), &mut provider, paths).unwrap()
    })
}

pub const APP_MANIFEST: &str = r#"
[package]
name = "fixture"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/app" = { path = "../registry/@fret_ui/app" }
"@fret_ui/game" = { path = "../registry/@fret_ui/game" }
"@fret_ui/hud_recipes" = { path = "../registry/@fret_ui/hud_recipes" }
"@fret_ui/icons" = { path = "../registry/@fret_ui/icons" }
"@fret_ui/stories" = { path = "../registry/@fret_ui/stories" }
"@fret_ui/studio" = { path = "../registry/@fret_ui/studio" }
"#;

#[track_caller]
pub fn fixture(source: &str) -> UiBlueprint {
    fixture_with_files(source, &[])
}

#[track_caller]
pub fn fixture_with_files(source: &str, files: &[(&str, &str)]) -> UiBlueprint {
    let files = [("fret.toml", APP_MANIFEST), ("src/main.fret", source)]
        .into_iter()
        .chain(files.iter().copied())
        .collect::<Vec<_>>();
    MemoryFixtureAssets::new(&files)
        .with_packages(packages())
        .load("src/main.fret")
        .unwrap()
}

#[track_caller]
pub fn part(ui: &FretTester, name: &str) -> NodeId {
    let mut matches = parts(ui, name);
    let node = matches
        .next()
        .unwrap_or_else(|| panic!("missing part {name}"));
    assert!(matches.next().is_none(), "multiple parts named {name}");
    node
}

pub fn parts<'a>(ui: &'a FretTester, name: &'a str) -> impl Iterator<Item = NodeId> + 'a {
    let mount = ui.mounted().unwrap();
    mount
        .live_nodes()
        .filter(move |&node| mount.part(node) == Some(name))
}

#[track_caller]
pub fn source(uri: &str) -> &'static str {
    let AssetStatus::Ready {
        bytes: AssetBytes::Static(bytes),
        ..
    } = BuiltinAssetProvider::new().fetch(uri)
    else {
        panic!("missing embedded source {uri}");
    };
    std::str::from_utf8(bytes).unwrap()
}

pub fn project(uri: &str, overlay: impl Fn(&AssetUri) -> Option<Vec<u8>>) -> ProjectCompilation {
    let provider = BuiltinAssetProvider::new();
    let uri = provider.package_roots().resolve(uri).unwrap();
    packages()
        .compile_entry(&uri, overlay)
        .unwrap()
        .unwrap_or_else(|| panic!("missing {uri}"))
}

#[track_caller]
pub fn load(uri: &str) -> UiBlueprint {
    blueprint(&project(uri, |_| None))
}

pub fn blueprint(project: &ProjectCompilation) -> UiBlueprint {
    project
        .blueprint()
        .unwrap()
        .unwrap_or_else(|| panic!("{:?}", project.diagnostics))
}
