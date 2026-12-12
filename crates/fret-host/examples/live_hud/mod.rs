mod acceptance;
mod gpu;
mod hud;
mod sources;
mod window;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, PackageRoots};
use fret_host::hot_reload::FsAssetProvider;

use gpu::{Gpu, ShaderChange};
use hud::{FONT_FILES, Hud, RESOURCE_DIR, SHADER};
use sources::{BlueprintSources, HudBlueprint};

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
    source_time: Duration,
    mount_time: Duration,
    shader: Option<ShaderChange>,
}

fn initial_blueprint(
    assets: &mut dyn AssetProvider,
    atlas: &AssetBytes,
) -> Result<(BlueprintSources, HudBlueprint)> {
    let mut sources = BlueprintSources::new(AssetUri::new(THEMED_HUD)?);
    let blueprint = sources
        .load(&mut HudAssets(assets), Some(atlas))?
        .ok_or("HUD source imports are pending")?;
    sources.commit(assets);
    Ok((sources, blueprint))
}

struct Live {
    hud: Hud,
    gpu: Gpu,
    assets: FsAssetProvider,
    sources: BlueprintSources,
    atlas_bytes: AssetBytes,
    pending: Changes,
}

impl Live {
    fn new(mut gpu: Gpu, root: &Path, wake: impl Fn() + Send + 'static) -> Result<Self> {
        let mut assets = FsAssetProvider::with_atomic_save_wakeup(root, wake)?;
        let text = hud::fonts(&mut assets)?;
        let (sprite, page) = hud::atlas(&mut assets)?;
        let atlas_bytes = hud::read_asset(&mut assets, page.image.as_str())?;
        let (sources, blueprint) = initial_blueprint(&mut assets, &atlas_bytes)?;
        let shader = gpu.prepare_shader(&mut assets)?;
        let view = gpu.prepare_page(page, atlas_bytes.clone(), sprite.frame)?;
        let (material, glow) = gpu.install_shader(shader);
        gpu.install_page(sprite.texture, view)?;
        let mut hud = Hud::new(blueprint, text, material, sprite)?;
        hud.set_material(material, glow);
        Ok(Self {
            hud,
            gpu,
            assets,
            sources,
            atlas_bytes,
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

        let atlas = if self.pending.atlas {
            let (sprite, page) = hud::atlas(&mut self.assets)?;
            let bytes = hud::read_asset(&mut self.assets, page.image.as_str())?;
            let view = self.gpu.prepare_page(page, bytes.clone(), sprite.frame)?;
            Some((sprite, view, bytes))
        } else {
            None
        };
        let source_start = Instant::now();
        let blueprint = if self.pending.blueprint {
            let atlas_bytes = atlas
                .as_ref()
                .map_or(&self.atlas_bytes, |(_, _, bytes)| bytes);
            let Some(blueprint) = self
                .sources
                .load(&mut HudAssets(&mut self.assets), Some(atlas_bytes))?
            else {
                return Ok(None);
            };
            Some(blueprint)
        } else {
            None
        };
        let source_time = source_start.elapsed();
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

        // Patch validates before touching the tree. Publish prepared resources only after it succeeds.
        let mount_start = Instant::now();
        if let Some(blueprint) = blueprint {
            self.hud.patch(blueprint, mount_start)?;
            self.sources.commit(&mut self.assets);
        }
        let mount_time = mount_start.elapsed();
        let shader = shader.map(|shader| {
            let change = shader.change();
            let (material, glow) = self.gpu.install_shader(shader);
            self.hud.set_material(material, glow);
            change
        });
        if let Some(fonts) = fonts {
            self.hud.set_fonts(fonts);
        }
        if let Some((sprite, view, bytes)) = atlas {
            self.gpu.install_page(sprite.texture, view)?;
            self.hud.set_sprite(sprite);
            self.atlas_bytes = bytes;
        }
        self.pending = Changes::default();
        Ok(Some(Reload {
            elapsed: start.elapsed(),
            source_time,
            mount_time,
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
        content: BTreeMap<&'static str, (&'static str, u64)>,
        revision: u64,
        released: Vec<AssetUri>,
    }

    impl Sources {
        fn set(&mut self, uri: &'static str, source: &'static str) {
            self.revision += 1;
            self.content.insert(uri, (source, self.revision));
        }
    }

    impl AssetProvider for Sources {
        fn fetch(&mut self, uri: &str) -> AssetStatus {
            self.content
                .get(uri)
                .map_or(AssetStatus::NotFound, |&(source, rev)| AssetStatus::Ready {
                    bytes: AssetBytes::Static(source.as_bytes()),
                    rev,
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
        for (uri, source) in [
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
        ] {
            assets.set(uri, source);
        }
        let mut sources = BlueprintSources::new(root);
        assert!(sources.load(&mut assets, None).unwrap().is_some());
        sources.commit(&mut assets);

        assets.set(
            "hud.fret",
            r#"@fret(1)
import { HudPanel } from "./abandoned.fret"

export component PlayerHud() { HudPanel() }"#,
        );
        assert!(sources.load(&mut assets, None).unwrap().is_none());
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
        assert!(sources.load(&mut assets, None).is_err());
        assert!(sources.contains(&replacement));
        assert!(!sources.contains(&abandoned));
        assert!(sources.contains(&old));
        assert_eq!(assets.released, std::slice::from_ref(&abandoned));

        assets.set(
            "lib/current.fret",
            r#"@fret(1)
export import { HudPanel } from "./nested.fret""#,
        );
        assert!(sources.load(&mut assets, None).unwrap().is_none());
        assert!(sources.contains(&replacement));
        assert!(sources.contains(&leaf));
        assert!(sources.contains(&old));

        assets.set(
            "lib/nested.fret",
            r#"@fret(1)
export component HudPanel() { frame }"#,
        );
        assert!(sources.load(&mut assets, None).unwrap().is_some());
        assert_eq!(assets.released, std::slice::from_ref(&abandoned));
        sources.commit(&mut assets);
        assert!(!sources.contains(&old));
        assert!(sources.contains(&leaf));
        assert_eq!(assets.released, [abandoned, old]);
    }
}
