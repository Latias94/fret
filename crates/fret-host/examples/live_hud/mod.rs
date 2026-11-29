mod acceptance;
mod gpu;
mod hud;
mod window;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fret_host::hot_reload::FsAssetProvider;

use gpu::{Gpu, ShaderChange};
use hud::{FONT_FILES, Hud, RESOURCE_DIR, SHADER};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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

struct Live {
    hud: Hud,
    gpu: Gpu,
    assets: FsAssetProvider,
    pending: Changes,
}

impl Live {
    fn new(mut gpu: Gpu, root: &Path, wake: impl Fn() + Send + 'static) -> Result<Self> {
        let mut assets = FsAssetProvider::with_wakeup(root, wake)?;
        let blueprint = hud::blueprint(&mut assets)?;
        let text = hud::fonts(&mut assets)?;
        let (sprite, page) = hud::atlas(&mut assets)?;
        let shader = gpu.prepare_shader(&mut assets)?;
        let view = gpu.load_page(&mut assets, &page)?;
        let (material, glow) = gpu.install_shader(shader);
        gpu.install_page(sprite.texture, view);
        let mut hud = Hud::new(blueprint, text, material, sprite)?;
        hud.set_glow(glow);
        Ok(Self {
            hud,
            gpu,
            assets,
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
            match uri.as_str() {
                SHADER => self.pending.shader = true,
                name if FONT_FILES.contains(&name) => self.pending.fonts = true,
                name if name.starts_with(RESOURCE_DIR) => self.pending.atlas = true,
                _ => self.pending.blueprint = true,
            }
        }

        let blueprint = self
            .pending
            .blueprint
            .then(|| hud::blueprint(&mut self.assets))
            .transpose()?;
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
            let view = self.gpu.load_page(&mut self.assets, &page)?;
            Some((sprite, view))
        } else {
            None
        };

        // Patch validates before touching the tree. Publish prepared resources only after it succeeds.
        if let Some(blueprint) = blueprint {
            self.hud.patch(blueprint)?;
        }
        let shader = shader.map(|shader| {
            let change = shader.change();
            let (_, glow) = self.gpu.install_shader(shader);
            self.hud.set_glow(glow);
            change
        });
        if let Some(fonts) = fonts {
            self.hud.set_fonts(fonts);
            self.gpu.clear_glyphs();
        }
        if let Some((sprite, view)) = atlas {
            self.gpu.install_page(sprite.texture, view);
            self.hud.set_sprite(sprite);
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
