use std::{collections::BTreeMap, error::Error};

use fret_data::{UiBlueprint, UiValue, runtime::FretBundle};
use fret_render::TextureId;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) struct SpriteBundle {
    pub bundle: FretBundle,
    pub textures: Vec<([u8; 16], TextureId)>,
    assets: BTreeMap<u32, u32>,
    cues: BTreeMap<String, u32>,
}

impl SpriteBundle {
    #[allow(dead_code)]
    pub(super) fn compile(
        package: &str,
        source: &str,
        pngs: impl IntoIterator<Item = (TextureId, Vec<u8>)>,
    ) -> Result<Self> {
        Self::compile_with_cues(package, source, pngs, std::iter::empty::<(&str, Vec<u8>)>())
    }

    pub(super) fn compile_with_cues<'a>(
        package: &str,
        source: &str,
        pngs: impl IntoIterator<Item = (TextureId, Vec<u8>)>,
        cue_files: impl IntoIterator<Item = (&'a str, Vec<u8>)>,
    ) -> Result<Self> {
        let cue_list: Vec<(String, Vec<u8>)> = cue_files
            .into_iter()
            .map(|(path, bytes)| (path.to_owned(), bytes))
            .collect();
        let include = if cue_list.is_empty() {
            "['assets/*.png']"
        } else {
            "['assets/*.png', 'assets/**/*.wav']"
        };
        let manifest = format!(
            "[package]\nname = '{package}'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n\
             [assets]\ninclude = {include}\n"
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
        let mut cue_names = BTreeMap::new();
        for (name, bytes) in cue_list {
            if cue_names.insert(name.clone(), ()).is_some() {
                return Err(format!("duplicate cue asset {name}").into());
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
        let mut cues = BTreeMap::new();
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
            } else if cue_names.contains_key(name) {
                cues.insert(name.to_owned(), id);
            }
        }
        if assets.len() != names.len() {
            return Err("a sprite was not included in the compiled asset table".into());
        }
        if cues.len() != cue_names.len() {
            return Err("a cue was not included in the compiled asset table".into());
        }
        Ok(Self {
            bundle,
            textures,
            assets,
            cues,
        })
    }

    pub(super) fn image(&self, texture: TextureId) -> Result<UiValue> {
        self.assets
            .get(&texture.0)
            .map(|&id| UiValue::U64(u64::from(id)))
            .ok_or_else(|| format!("unregistered sprite texture {}", texture.0).into())
    }

    #[allow(dead_code)]
    pub(super) fn cue(&self, path: &str) -> Result<UiValue> {
        self.cues
            .get(path)
            .map(|&id| UiValue::U64(u64::from(id)))
            .ok_or_else(|| format!("unregistered cue asset {path}").into())
    }
}

#[allow(dead_code)]
pub(super) fn minimal_wav() -> Vec<u8> {
    // 44-byte canonical silent RIFF/WAVE header (16-bit mono 44.1 kHz, 0 samples).
    let mut wav = Vec::with_capacity(44);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&36u32.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&44_100u32.to_le_bytes());
    wav.extend_from_slice(&88_200u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&0u32.to_le_bytes());
    wav
}

pub(super) fn encode_png([width, height]: [u32; 2], rgba: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(rgba)?;
    Ok(bytes)
}
