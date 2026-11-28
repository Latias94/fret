mod acceptance;
mod gpu;
mod hud;
mod window;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fret_host::hot_reload::FsAssetProvider;

use gpu::Gpu;
use hud::{FONT_FILES, Hud, SHADER};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Paths {
    source: PathBuf,
    resources: PathBuf,
}

impl Paths {
    fn repository() -> Self {
        let host = Path::new(env!("CARGO_MANIFEST_DIR"));
        Self {
            source: host.join("../../examples"),
            resources: host.join("examples/assets"),
        }
    }

    fn watch(
        &self,
        wake: impl Fn() + Clone + Send + 'static,
    ) -> Result<(FsAssetProvider, FsAssetProvider)> {
        Ok((
            FsAssetProvider::with_wakeup(&self.source, wake.clone())?,
            FsAssetProvider::with_wakeup(&self.resources, wake)?,
        ))
    }
}

#[derive(Default)]
struct Changes {
    blueprint: bool,
    shader: bool,
    atlas: bool,
    fonts: bool,
}

struct Live {
    hud: Hud,
    gpu: Gpu,
    source: FsAssetProvider,
    resources: FsAssetProvider,
    pending: Changes,
}

impl Live {
    fn new(gpu: Gpu, paths: &Paths, wake: impl Fn() + Clone + Send + 'static) -> Result<Self> {
        let (mut source, mut resources) = paths.watch(wake)?;
        let blueprint = hud::blueprint(&mut source)?;
        let text = hud::fonts(&mut resources)?;
        let (sprite, page) = hud::atlas(&mut resources)?;
        let pipeline = gpu.compile_shader(&mut source)?;
        let view = gpu.load_page(&mut resources, &page)?;
        let mut gpu = gpu;
        let material = gpu.install_shader(pipeline);
        gpu.install_page(sprite.texture, view);
        let hud = Hud::new(blueprint, text, material, sprite)?;
        Ok(Self {
            hud,
            gpu,
            source,
            resources,
            pending: Changes::default(),
        })
    }

    fn reload(&mut self) -> Result<Option<Duration>> {
        let start = Instant::now();
        let source = self.source.poll_changes();
        let resources = self.resources.poll_changes();
        for error in source.errors.into_iter().chain(resources.errors) {
            eprintln!("Asset watcher: {error}");
        }
        if source.changed.is_empty() && resources.changed.is_empty() {
            return Ok(None);
        }
        for uri in source.changed {
            if uri.as_str() == SHADER {
                self.pending.shader = true;
            } else {
                self.pending.blueprint = true;
            }
        }
        for uri in resources.changed {
            if FONT_FILES.contains(&uri.as_str()) {
                self.pending.fonts = true;
            } else {
                self.pending.atlas = true;
            }
        }

        let blueprint = self
            .pending
            .blueprint
            .then(|| hud::blueprint(&mut self.source))
            .transpose()?;
        let pipeline = self
            .pending
            .shader
            .then(|| self.gpu.compile_shader(&mut self.source))
            .transpose()?;
        let fonts = self
            .pending
            .fonts
            .then(|| hud::fonts(&mut self.resources))
            .transpose()?;
        let atlas = if self.pending.atlas {
            let (sprite, page) = hud::atlas(&mut self.resources)?;
            let view = self.gpu.load_page(&mut self.resources, &page)?;
            Some((sprite, view))
        } else {
            None
        };

        // Patch validates before touching the tree. Publish prepared resources only after it succeeds.
        if let Some(blueprint) = blueprint {
            self.hud.patch(blueprint)?;
        }
        if let Some(pipeline) = pipeline {
            self.gpu.install_shader(pipeline);
        }
        if let Some(fonts) = fonts {
            self.hud.set_fonts(fonts);
            self.gpu.clear_glyphs();
        }
        if let Some((sprite, view)) = atlas {
            self.gpu.install_page(sprite.texture, view);
            self.hud.set_sprite(sprite);
        }
        self.pending = Changes::default();
        Ok(Some(start.elapsed()))
    }
}

pub fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let paths = Paths::repository();
    match (args.next().as_deref(), args.next()) {
        (None, None) => window::run(paths),
        (Some("--headless"), None) => acceptance::run(&paths),
        (Some("--headless-input"), None) => acceptance::input_only(&paths),
        _ => Err("usage: live_hud [--headless | --headless-input]".into()),
    }
}
