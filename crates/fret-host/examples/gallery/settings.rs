use fret_core::UiValue;
use fret_data::{DataStore, patch::MountedBlueprint};

use super::{record, text};

pub(super) const SETTINGS_PATH: &str = "showcase.settings";

#[derive(Clone, PartialEq, Eq)]
struct Settings {
    name: String,
    samples: u8,
}

impl Settings {
    fn read(store: &DataStore) -> Option<(Self, u64)> {
        let path = store.find_path(SETTINGS_PATH)?;
        let value = store.get(path)?.as_object()?;
        let name = value.get("name")?.as_str()?.to_owned();
        let samples = u8::try_from(value.get("samples")?.as_i64()?).ok()?;
        Some((Self { name, samples }, store.revision(path)?))
    }

    fn write(&self, store: &mut DataStore) -> bool {
        let path = store.path(SETTINGS_PATH);
        store.set(
            path,
            record([
                ("name", text(&self.name)),
                ("samples", UiValue::I64(i64::from(self.samples))),
            ]),
        )
    }
}

fn revision(store: &DataStore) -> Option<u64> {
    store.revision(store.find_path(SETTINGS_PATH)?)
}

struct Draft {
    baseline: Settings,
    revision: u64,
    attempted_save: bool,
}

#[derive(Default)]
pub(super) struct SettingsForm {
    draft: Option<Draft>,
    undo: Vec<Settings>,
    undo_revision: Option<u64>,
}

impl SettingsForm {
    pub(super) fn seed(store: &mut DataStore) {
        Settings {
            name: "Atlas".into(),
            samples: 8,
        }
        .write(store);
    }

    pub(super) fn open(&mut self, store: &mut DataStore, mount: &MountedBlueprint) {
        let Some((baseline, revision)) = Settings::read(store) else {
            return;
        };
        set(store, mount, "draft_name", text(&baseline.name));
        set(
            store,
            mount,
            "draft_samples",
            text(&baseline.samples.to_string()),
        );
        self.draft = Some(Draft {
            baseline,
            revision,
            attempted_save: false,
        });
        set(store, mount, "settings_open", true.into());
    }

    pub(super) fn close(&mut self, store: &mut DataStore, mount: &MountedBlueprint) {
        self.draft = None;
        set(store, mount, "settings_open", false.into());
        set(store, mount, "draft_name", text(""));
        set(store, mount, "draft_samples", text(""));
    }

    pub(super) fn save(&mut self, store: &mut DataStore, mount: &MountedBlueprint) -> bool {
        let Some(draft) = &mut self.draft else {
            return false;
        };
        let Some(current_revision) = revision(store) else {
            return false;
        };
        if draft.revision != current_revision {
            return false;
        }
        let Some(samples) = parse_samples(draft_text(store, mount, "draft_samples")) else {
            draft.attempted_save = true;
            return false;
        };
        let edited = Settings {
            name: draft_text(store, mount, "draft_name").to_owned(),
            samples,
        };
        if edited != draft.baseline {
            if !edited.write(store) {
                return false;
            }
            if self.undo_revision != Some(current_revision) {
                self.undo.clear();
            }
            self.undo.push(draft.baseline.clone());
            self.undo_revision = revision(store);
        }
        self.close(store, mount);
        true
    }

    pub(super) fn undo(&mut self, store: &mut DataStore) -> bool {
        if !self.can_undo(store) {
            return false;
        }
        if let Some(previous) = self.undo.last()
            && previous.write(store)
        {
            self.undo.pop();
            self.undo_revision = revision(store);
            return true;
        }
        false
    }

    fn can_undo(&self, store: &DataStore) -> bool {
        !self.undo.is_empty() && revision(store) == self.undo_revision
    }

    pub(super) fn refresh(&self, store: &mut DataStore, mount: &MountedBlueprint) {
        let (mut dirty, mut stale, mut error) = (false, false, "");
        if let Some(draft) = &self.draft {
            let name = draft_text(store, mount, "draft_name");
            let samples = draft_text(store, mount, "draft_samples");
            stale = revision(store) != Some(draft.revision);
            dirty = name != draft.baseline.name || samples != draft.baseline.samples.to_string();
            if draft.attempted_save && parse_samples(samples).is_none() {
                error = "Samples must be a whole number from 1 to 64.";
            }
        }
        set(store, mount, "settings_dirty", dirty.into());
        set(store, mount, "settings_stale", stale.into());
        set(store, mount, "settings_error", text(error));
        let can_undo = self.can_undo(store);
        let path = store.path("showcase.settings_can_undo");
        let _ = store.set(path, can_undo.into());
    }
}

fn parse_samples(text: &str) -> Option<u8> {
    text.trim()
        .parse()
        .ok()
        .filter(|value| (1..=64).contains(value))
}

fn draft_text<'a>(store: &'a DataStore, mount: &MountedBlueprint, name: &str) -> &'a str {
    store
        .find_path(&mount.namespace().qualify(name))
        .and_then(|path| store.get(path))
        .and_then(UiValue::as_str)
        .unwrap_or_default()
}

fn set(store: &mut DataStore, mount: &MountedBlueprint, name: &str, value: UiValue) {
    if let Some(path) = store.find_path(&mount.namespace().qualify(name)) {
        let _ = store.set(path, value);
    }
}

pub(super) fn change_samples_in_host(store: &mut DataStore, samples: u8) -> bool {
    let Some((mut settings, _)) = Settings::read(store) else {
        return false;
    };
    settings.samples = samples;
    settings.write(store)
}
