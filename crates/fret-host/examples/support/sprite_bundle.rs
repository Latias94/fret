use std::{collections::BTreeMap, error::Error};

use fret_data::{UiBlueprint, UiValue, runtime::FretBundle};
use fret_render::TextureId;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) struct SpriteBundle {
    pub bundle: FretBundle,
    pub textures: Vec<([u8; 16], TextureId)>,
    assets: BTreeMap<u32, u32>,
}

impl SpriteBundle {
    pub(super) fn compile(
        package: &str,
        source: &str,
        pngs: impl IntoIterator<Item = (TextureId, Vec<u8>)>,
    ) -> Result<Self> {
        let manifest = format!(
            "[package]\nname = '{package}'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n\
             [assets]\ninclude = ['assets/*.png']\n"
        );
        let mut files = vec![
            ("fret.toml".into(), manifest.into_bytes()),
            ("src/main.fret".into(), source.as_bytes().to_vec()),
        ];
        let mut names = BTreeMap::new();
        for (texture, bytes) in pngs {
            let name = format!("assets/{}.png", texture.0);
            if names.insert(name.clone(), texture).is_some() {
                return Err(format!("duplicate sprite texture {}", texture.0).into());
            }
            files.push((name, bytes));
        }
        let module =
            UiBlueprint::from_package_files("", files)?.compile(fret_base::CONTROL_TAGS)?;
        let bundle = FretBundle::from_fretb(
            module
                .fretb_bytes()
                .ok_or("missing compiled sprite bundle")?,
            &Default::default(),
        )?;
        let mut assets = BTreeMap::new();
        let mut textures = Vec::with_capacity(names.len());
        for id in 0..bundle.asset_count() {
            let descriptor = bundle
                .asset(id)
                .ok_or("missing compiled asset descriptor")?;
            let name = bundle
                .string(descriptor.path_id)
                .ok_or("missing compiled asset path")?;
            if let Some(&texture) = names.get(name) {
                textures.push((descriptor.digest, texture));
                assets.insert(texture.0, id);
            }
        }
        if assets.len() != names.len() {
            return Err("a sprite was not included in the compiled asset table".into());
        }
        Ok(Self {
            bundle,
            textures,
            assets,
        })
    }

    pub(super) fn image(&self, texture: TextureId) -> Result<UiValue> {
        self.assets
            .get(&texture.0)
            .map(|&id| UiValue::U64(u64::from(id)))
            .ok_or_else(|| format!("unregistered sprite texture {}", texture.0).into())
    }
}

pub(super) fn encode_png([width, height]: [u32; 2], rgba: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(rgba)?;
    Ok(bytes)
}
