mod acceptance;
mod gpu;
mod hud;
mod window;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fret_data::asset::{
    AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, PackageRoots, load_blueprint,
};
use fret_data::{BlueprintError, UiBlueprint};
use fret_host::hot_reload::FsAssetProvider;

use gpu::{Gpu, ShaderChange};
use hud::{FONT_FILES, Hud, RESOURCE_DIR, SHADER};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const THEMED_HUD: &str = "themed_hud.fret";

struct HudAssets<'a>(&'a mut dyn AssetProvider);

impl AssetProvider for HudAssets<'_> {
    fn package_roots(&self) -> &PackageRoots {
        self.0.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.0.supports_scheme(scheme)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if uri == THEMED_HUD {
            return AssetStatus::Ready {
                bytes: AssetBytes::Static(include_bytes!("themed_hud.fret")),
                rev: 1,
            };
        }
        self.0.fetch(uri)
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        if uri == THEMED_HUD {
            return Some(1);
        }
        self.0.revision(uri)
    }

    fn release(&mut self, uri: &AssetUri) {
        if uri.as_str() != THEMED_HUD {
            self.0.release(uri);
        }
    }
}

fn examples_dir() -> PathBuf {
    std::env::var_os("FRET_EXAMPLES_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples"),
        PathBuf::from,
    )
}

#[derive(Default)]
struct Changes {
    blueprint: bool,
    shader: bool,
    atlas: bool,
    fonts: bool,
}

#[derive(Debug)]
struct Reload {
    elapsed: Duration,
    shader: Option<ShaderChange>,
}

struct BlueprintSources {
    root: AssetUri,
    mounted: BTreeSet<AssetUri>,
    candidate: BTreeSet<AssetUri>,
}

impl BlueprintSources {
    fn new(root: AssetUri, blueprint: &UiBlueprint) -> Self {
        Self {
            root,
            mounted: blueprint
                .dependencies
                .iter()
                .map(|dep| dep.uri.clone())
                .collect(),
            candidate: BTreeSet::new(),
        }
    }

    fn load(
        &mut self,
        assets: &mut dyn AssetProvider,
    ) -> std::result::Result<LoadOutcome, BlueprintError> {
        let mut attempt = WatchAttempt {
            assets,
            uris: BTreeSet::new(),
        };
        let result = load_blueprint(&mut attempt, &self.root);
        for uri in self.candidate.difference(&attempt.uris) {
            if !self.mounted.contains(uri) {
                attempt.assets.release(uri);
            }
        }
        self.candidate = attempt.uris;
        result
    }

    fn contains(&self, uri: &AssetUri) -> bool {
        self.mounted.contains(uri) || self.candidate.contains(uri)
    }

    fn commit(&mut self, assets: &mut dyn AssetProvider) {
        for uri in self.mounted.difference(&self.candidate) {
            assets.release(uri);
        }
        self.mounted = std::mem::take(&mut self.candidate);
    }
}

// Track attempted fetches even when a source error stops the graph walk.
struct WatchAttempt<'a> {
    assets: &'a mut dyn AssetProvider,
    uris: BTreeSet<AssetUri>,
}

impl AssetProvider for WatchAttempt<'_> {
    fn package_roots(&self) -> &PackageRoots {
        self.assets.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.assets.supports_scheme(scheme)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Ok(uri) = self.package_roots().resolve(uri) {
            self.uris.insert(uri);
        }
        match self.assets.fetch(uri) {
            AssetStatus::NotFound => AssetStatus::Pending,
            status => status,
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets.revision(uri)
    }
}

struct Live {
    hud: Hud,
    gpu: Gpu,
    assets: FsAssetProvider,
    sources: BlueprintSources,
    pending: Changes,
}

impl Live {
    fn new(mut gpu: Gpu, root: &Path, wake: impl Fn() + Send + 'static) -> Result<Self> {
        let mut assets = FsAssetProvider::with_wakeup(root, wake)?;
        let blueprint = hud::blueprint(&mut assets)?;
        let sources = BlueprintSources::new(AssetUri::new(THEMED_HUD)?, &blueprint);
        let text = hud::fonts(&mut assets)?;
        let (sprite, page) = hud::atlas(&mut assets)?;
        let shader = gpu.prepare_shader(&mut assets)?;
        let view = gpu.load_page(&mut assets, page)?;
        let (material, glow) = gpu.install_shader(shader);
        gpu.install_page(sprite.texture, view)?;
        let mut hud = Hud::new(blueprint, text, material, sprite)?;
        hud.set_glow(glow);
        Ok(Self {
            hud,
            gpu,
            assets,
            sources,
            pending: Changes::default(),
        })
    }

    fn reload(&mut self) -> Result<Option<Reload>> {
        let start = Instant::now();
        let changes = self.assets.poll_changes();
        for error in changes.errors {
            eprintln!("Asset watcher: {error}");
        }
        if changes.changed.is_empty() {
            return Ok(None);
        }
        for uri in changes.changed {
            let blueprint = self.sources.contains(&uri);
            self.pending.blueprint |= blueprint;
            match uri.as_str() {
                SHADER => self.pending.shader = true,
                name if FONT_FILES.contains(&name) => self.pending.fonts = true,
                name if name.starts_with(RESOURCE_DIR) => self.pending.atlas = true,
                _ => {}
            }
        }

        if !(self.pending.blueprint
            || self.pending.shader
            || self.pending.fonts
            || self.pending.atlas)
        {
            return Ok(None);
        }

        let blueprint = if self.pending.blueprint {
            match self.sources.load(&mut HudAssets(&mut self.assets))? {
                LoadOutcome::Ready(blueprint) => {
                    hud::validate_blueprint(&blueprint)?;
                    Some(blueprint)
                }
                LoadOutcome::Pending { .. } => return Ok(None),
            }
        } else {
            None
        };
        let shader = self
            .pending
            .shader
            .then(|| self.gpu.prepare_shader(&mut self.assets))
            .transpose()?;
        let fonts = self
            .pending
            .fonts
            .then(|| hud::fonts(&mut self.assets))
            .transpose()?;
        let atlas = if self.pending.atlas {
            let (sprite, page) = hud::atlas(&mut self.assets)?;
            let view = self.gpu.load_page(&mut self.assets, page)?;
            Some((sprite, view))
        } else {
            None
        };

        // Patch validates before touching the tree. Publish prepared resources only after it succeeds.
        if let Some(blueprint) = blueprint {
            self.hud.patch(blueprint)?;
            self.sources.commit(&mut self.assets);
        }
        let shader = shader.map(|shader| {
            let change = shader.change();
            let (_, glow) = self.gpu.install_shader(shader);
            self.hud.set_glow(glow);
            change
        });
        if let Some(fonts) = fonts {
            self.hud.set_fonts(fonts);
        }
        if let Some((sprite, view)) = atlas {
            self.gpu.install_page(sprite.texture, view)?;
            self.hud.set_sprite(sprite)?;
        }
        self.pending = Changes::default();
        Ok(Some(Reload {
            elapsed: start.elapsed(),
            shader,
        }))
    }
}

pub fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let root = examples_dir();
    match (args.next().as_deref(), args.next()) {
        (None, None) => window::run(root),
        (Some("--headless"), None) => acceptance::run(&root),
        (Some("--headless-input"), None) => acceptance::input_only(&root),
        _ => Err("usage: live_hud [--headless | --headless-input]".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use fret_data::asset::AssetBytes;

    use super::*;

    #[test]
    fn authored_hud_routes_gamepad_and_devtools_without_a_window() -> Result<()> {
        acceptance::input_only(&examples_dir())
    }

    #[derive(Default)]
    struct Sources {
        content: BTreeMap<&'static str, &'static str>,
        released: Vec<AssetUri>,
    }

    impl Sources {
        fn set(&mut self, uri: &'static str, source: &'static str) {
            self.content.insert(uri, source);
        }
    }

    impl AssetProvider for Sources {
        fn fetch(&mut self, uri: &str) -> AssetStatus {
            self.content
                .get(uri)
                .map_or(AssetStatus::NotFound, |source| AssetStatus::Ready {
                    bytes: AssetBytes::Static(source.as_bytes()),
                    rev: 1,
                })
        }

        fn revision(&self, _: &str) -> Option<u64> {
            None
        }

        fn release(&mut self, uri: &AssetUri) {
            self.released.push(uri.clone());
        }
    }

    #[test]
    fn keeps_mounted_sources_through_pending_and_rejected_reload_attempts() {
        let root = AssetUri::new("hud.fret").unwrap();
        let old = AssetUri::new("old.fret").unwrap();
        let abandoned = AssetUri::new("abandoned.fret").unwrap();
        let replacement = AssetUri::new("lib/current.fret").unwrap();
        let leaf = AssetUri::new("lib/nested.fret").unwrap();
        let mut assets = Sources::default();
        assets.content.extend([
            (
                "hud.fret",
                r#"@fret(1)
import "./old.fret" as one
import "./old.fret" as two

export component PlayerHud() { text(f"{one::size} {two::size}") }"#,
            ),
            (
                "old.fret",
                r#"@fret(1)
export const size: Int = 5"#,
            ),
        ]);
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &root).unwrap() else {
            panic!("expected the original blueprint");
        };
        let mut sources = BlueprintSources::new(root, &blueprint);

        assets.set(
            "hud.fret",
            r#"@fret(1)
import { HudPanel } from "./abandoned.fret"

export component PlayerHud() { HudPanel() }"#,
        );
        assert!(matches!(
            sources.load(&mut assets).unwrap(),
            LoadOutcome::Pending { uris, .. } if uris == std::slice::from_ref(&abandoned)
        ));
        assert!(sources.contains(&abandoned));
        assert!(sources.contains(&old));
        assert!(assets.released.is_empty());

        assets.set(
            "hud.fret",
            r#"@fret(1)
import { HudPanel } from "./lib/current.fret"

export component PlayerHud() { HudPanel() }"#,
        );
        assets.set("lib/current.fret", "@fret(1)\nexport component Broken() {");
        assert!(sources.load(&mut assets).is_err());
        assert!(sources.contains(&replacement));
        assert!(!sources.contains(&abandoned));
        assert!(sources.contains(&old));
        assert_eq!(assets.released, std::slice::from_ref(&abandoned));

        assets.set(
            "lib/current.fret",
            r#"@fret(1)
export import { HudPanel } from "./nested.fret""#,
        );
        assert!(matches!(
            sources.load(&mut assets).unwrap(),
            LoadOutcome::Pending { uris, dependencies }
                if uris == std::slice::from_ref(&leaf)
                    && dependencies.iter().any(|dep| dep.uri == replacement)
        ));
        assert!(sources.contains(&leaf));
        assert!(sources.contains(&old));

        assets.set(
            "lib/nested.fret",
            r#"@fret(1)
export component HudPanel() { frame }"#,
        );
        assert!(matches!(
            sources.load(&mut assets).unwrap(),
            LoadOutcome::Ready(_)
        ));
        assert_eq!(assets.released, std::slice::from_ref(&abandoned));
        sources.commit(&mut assets);
        assert!(!sources.contains(&old));
        assert!(sources.contains(&leaf));
        assert_eq!(assets.released, [abandoned, old]);
    }
}
