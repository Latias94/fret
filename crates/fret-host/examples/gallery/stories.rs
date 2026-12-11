use std::{collections::BTreeMap, fs, path::Path};

use fret_base::TreeRow;
use fret_data::{DataStore, UiValue, asset::AssetUri, blueprint::parse_story_id};

use super::{Result, package, record, set_list, text};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StoryFixture {
    AppWorkspace,
    AppCraft,
    AppCollections,
    StudioWorkspace,
}

impl StoryFixture {
    fn named(name: &str) -> Result<Self> {
        match name {
            "app.workspace" => Ok(Self::AppWorkspace),
            "app.craft" => Ok(Self::AppCraft),
            "app.collections" => Ok(Self::AppCollections),
            "studio.workspace" => Ok(Self::StudioWorkspace),
            _ => Err(format!("unknown story fixture {name:?}").into()),
        }
    }

    pub(super) fn seed(self, store: &mut DataStore) {
        if self == Self::StudioWorkspace {
            set_list(store, "gallery.outliner_selection", [text("camera")]);
            set_list(store, "gallery.log", Self::log_rows());
        }
    }

    pub(super) fn outliner_rows() -> [TreeRow; 4] {
        [
            ("scene", "Scene root", None),
            ("camera", "Camera Rig", Some("scene")),
            ("key", "Key light", Some("scene")),
            ("stage", "Stage", Some("scene")),
        ]
        .map(|(key, label, parent)| {
            let mut row = TreeRow::new(key, label);
            row.expanded = key == "scene";
            row.parent = parent.map(Into::into);
            row
        })
    }

    pub(super) fn log_rows() -> [UiValue; 3] {
        [
            ("09:41:02", "Info", "Scene loaded"),
            ("09:41:03", "Warning", "Texture pack offline"),
            ("09:41:04", "Info", "Using local preview"),
        ]
        .map(|(time, level, message)| {
            record([
                ("time", text(time)),
                ("level", text(level)),
                ("message", text(message)),
            ])
        })
    }
}

pub(super) struct StoryHeader {
    pub id: String,
    pub title: String,
    pub viewport: [u32; 2],
    pub fixture: Option<StoryFixture>,
}

pub(super) struct Story {
    pub uri: AssetUri,
    pub header: StoryHeader,
}

pub(super) struct StoryCatalog(BTreeMap<String, Story>);

impl StoryCatalog {
    pub(super) fn discover() -> Result<Self> {
        let root = package::repository().join("registries/stories/src");
        let mut catalog = Self(BTreeMap::new());
        catalog.visit(&root, &root)?;
        Ok(catalog)
    }

    fn visit(&mut self, root: &Path, directory: &Path) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                self.visit(root, &path)?;
                continue;
            }
            if !kind.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("fret") {
                continue;
            }
            let source = fs::read_to_string(&path)?;
            let Some((id, _)) = parse_story_id(&source)? else {
                continue;
            };
            let metadata = source
                .lines()
                .find_map(|line| line.strip_prefix("// fret-story "))
                .ok_or_else(|| format!("missing display metadata for story {id:?}"))?;
            let value: serde_json::Value = serde_json::from_str(metadata)?;
            let title = value["title"]
                .as_str()
                .filter(|title| !title.trim().is_empty())
                .ok_or("story title is empty or missing")?
                .to_owned();
            let viewport: [u32; 2] = serde_json::from_value(value["viewport"].clone())?;
            if value["schema"].as_u64() != Some(1) || viewport.contains(&0) {
                return Err(format!("invalid display metadata for story {id:?}").into());
            }
            let fixture = value["fixture"]
                .as_str()
                .map(StoryFixture::named)
                .transpose()?;
            let relative = path
                .strip_prefix(root)?
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let uri = AssetUri::new(&format!("@fret_ui/stories/{relative}"))?;
            let story = Story {
                uri,
                header: StoryHeader {
                    id: id.clone(),
                    title,
                    viewport,
                    fixture,
                },
            };
            if self.0.insert(id.clone(), story).is_some() {
                return Err(format!("duplicate @story id {id:?}").into());
            }
        }
        Ok(())
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Story> {
        self.0.values()
    }
}

pub(super) struct StoryMotion {
    time_ms: f64,
    opening: bool,
    playing: bool,
}

impl Default for StoryMotion {
    fn default() -> Self {
        Self {
            time_ms: Self::DURATION_MS,
            opening: true,
            playing: false,
        }
    }
}

impl StoryMotion {
    pub(super) const DURATION_MS: f64 = 200.0;

    pub(super) fn playing(&self) -> bool {
        self.playing
    }

    pub(super) fn publish(&self, store: &mut DataStore) {
        let position = self.time_ms / Self::DURATION_MS;
        for (name, value) in [
            ("showcase.motion_ms", (self.time_ms.round() as i64).into()),
            (
                "showcase.motion_progress",
                (position * position * (3.0 - 2.0 * position)).into(),
            ),
            (
                "showcase.motion_target",
                if self.opening { 1.0 } else { 0.0 }.into(),
            ),
            ("showcase.motion_playing", self.playing.into()),
        ] {
            let path = store.path(name);
            let _ = store.set(path, value);
        }
    }

    pub(super) fn apply_action(&mut self, action: &str, argument: &str) {
        match action {
            "gallery.motion.sample" => {
                if let Ok(sample) = argument.parse::<u16>() {
                    self.time_ms = f64::from(sample).min(Self::DURATION_MS);
                    self.playing = false;
                }
            }
            "gallery.motion.play" => {
                if !self.playing && self.at_target() {
                    self.opening = !self.opening;
                }
                self.playing = !self.playing;
            }
            "gallery.motion.reverse" => self.opening = !self.opening,
            "gallery.motion.step" => {
                self.playing = false;
                self.advance(16.0);
            }
            _ => {}
        }
    }

    pub(super) fn advance(&mut self, millis: f64) {
        let delta = if self.opening { millis } else { -millis };
        self.time_ms = (self.time_ms + delta).clamp(0.0, Self::DURATION_MS);
        if self.at_target() {
            self.playing = false;
        }
    }

    fn at_target(&self) -> bool {
        self.time_ms == if self.opening { Self::DURATION_MS } else { 0.0 }
    }
}
