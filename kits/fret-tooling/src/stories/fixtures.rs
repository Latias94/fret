use std::sync::Arc;

use fret_base::TreeRow;
use fret_data::{ActionId, DataStore, MountId, PathId, UiValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoryFixture {
    AppWorkspace,
    AppCraft,
    AppCollections,
    StudioWorkspace,
}

impl StoryFixture {
    pub(super) fn named(name: &str) -> Option<Self> {
        match name {
            "app.workspace" => Some(Self::AppWorkspace),
            "app.craft" => Some(Self::AppCraft),
            "app.collections" => Some(Self::AppCollections),
            "studio.workspace" => Some(Self::StudioWorkspace),
            _ => None,
        }
    }

    pub fn seed(self, store: &mut DataStore) {
        match self {
            Self::AppWorkspace => seed_workspace(store),
            Self::AppCraft => seed_craft(store),
            Self::AppCollections => seed_collections(store),
            Self::StudioWorkspace => seed_studio(store),
        }
    }

    /// Settles a story-local action. `prefix` is empty for a standalone story or the
    /// composed import namespace (including its trailing `::`).
    pub fn apply_action(
        self,
        store: &mut DataStore,
        mount: &MountId,
        prefix: &str,
        action: ActionId,
        payload: Option<&UiValue>,
    ) {
        self.apply_action_at(store, action, payload, |store, name| {
            store.find_path(&mount.qualify(&format!("{prefix}{name}")))
        });
    }

    /// Settles a fixture action using the host's mounted state resolver.
    pub fn apply_action_at(
        self,
        store: &mut DataStore,
        action: ActionId,
        payload: Option<&UiValue>,
        resolve: impl Fn(&DataStore, &str) -> Option<PathId>,
    ) {
        let Some(name) = store.action_interner().resolve(action) else {
            return;
        };
        let (path, value) = match (self, name) {
            (Self::AppWorkspace, "gallery.export") => ("export_open", true.into()),
            (Self::AppWorkspace, "gallery.export.cancel" | "gallery.export.confirm") => {
                ("export_open", false.into())
            }
            (Self::AppWorkspace, "gallery.confirm.open") => ("confirm_open", true.into()),
            (Self::AppWorkspace, "gallery.confirm.cancel" | "gallery.confirm.apply") => {
                ("confirm_open", false.into())
            }
            (Self::AppCraft, "gallery.menu.select") => (
                "menu_selection",
                text(payload.and_then(UiValue::as_str).unwrap_or("")),
            ),
            _ => return,
        };
        let clear_notes = name == "gallery.confirm.apply";
        let set_local = |store: &mut DataStore, name, value| {
            if let Some(path) = resolve(store, name) {
                let _ = store.set(path, value);
            }
        };
        set_local(store, path, value);
        if clear_notes {
            set_local(store, "workspace_notes", text(""));
        }
    }

    pub fn outliner_rows(self) -> Option<[TreeRow; 4]> {
        (self == Self::StudioWorkspace).then(|| {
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
        })
    }

    pub fn log_rows(self) -> Option<[UiValue; 3]> {
        (self == Self::StudioWorkspace).then(|| {
            [
                ("one", "09:41:02", "info", "Info", "Scene loaded"),
                ("two", "09:41:03", "warning", "Warn", "Texture pack offline"),
                ("three", "09:41:04", "info", "Info", "Using local preview"),
            ]
            .map(|(id, time, level, level_label, message)| {
                record([
                    ("id", text(id)),
                    ("time", text(time)),
                    ("level", text(level)),
                    ("level_label", text(level_label)),
                    ("message", text(message)),
                ])
            })
        })
    }
}

/// Playback state for the Craft motion demo. The host supplies elapsed time.
#[derive(Debug)]
pub struct StoryMotion {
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
    pub const DURATION_MS: f64 = 200.0;

    pub fn playing(&self) -> bool {
        self.playing
    }

    pub fn publish(&self, store: &mut DataStore) {
        let position = self.time_ms / Self::DURATION_MS;
        let eased = position * position * (3.0 - 2.0 * position);
        for (name, value) in [
            (
                "showcase.motion_ms",
                UiValue::I64(self.time_ms.round() as i64),
            ),
            ("showcase.motion_progress", UiValue::F64(eased)),
            (
                "showcase.motion_target",
                UiValue::I64(i64::from(self.opening)),
            ),
            ("showcase.motion_playing", UiValue::Bool(self.playing)),
        ] {
            set(store, name, value);
        }
    }

    pub fn apply_action(&mut self, action: &str, payload: &str) {
        match action {
            "gallery.motion.sample" => {
                if let Ok(sample) = payload.parse::<u16>() {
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

    pub fn advance(&mut self, millis: f64) {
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

fn seed_workspace(store: &mut DataStore) {
    list(
        store,
        "gallery.quality_options",
        [
            ("Draft", false),
            ("Balanced", false),
            ("High", false),
            ("Ultra", true),
        ]
        .map(|(label, disabled)| {
            record([
                ("id", text(label)),
                ("label", text(label)),
                ("disabled", disabled.into()),
            ])
        }),
    );
    set(store, "gallery.render_quality", text("Balanced"));
    seed_tabs(store);
}

fn seed_craft(store: &mut DataStore) {
    seed_tabs(store);
    list(
        store,
        "gallery.menu_items",
        [
            record([
                ("id", text("duplicate")),
                ("label", text("Duplicate")),
                ("shortcut", text("D")),
            ]),
            record([("id", text("divider")), ("separator", true.into())]),
            record([
                ("id", text("grid")),
                ("label", text("Include grid")),
                ("default_checked", false.into()),
            ]),
            record([
                ("id", text("export")),
                ("label", text("Export")),
                (
                    "items",
                    UiValue::List([item("png", "PNG"), item("jpeg", "JPEG")].into()),
                ),
            ]),
            record([
                ("id", text("archive")),
                ("label", text("Archive")),
                ("disabled", true.into()),
            ]),
        ],
    );
    list(
        store,
        "gallery.accordion",
        [
            (
                "preview",
                "Export options",
                "PNG previews use the current display profile.",
            ),
            (
                "metadata",
                "Metadata",
                "The project name is added to exported previews.",
            ),
        ]
        .map(panel),
    );
}

fn seed_tabs(store: &mut DataStore) {
    list(
        store,
        "gallery.tabs",
        [
            (
                "overview",
                "Overview",
                "Inspect the current project and its recent exports.",
            ),
            ("history", "History", "Review changes to your workspace."),
        ]
        .map(panel),
    );
}

fn seed_collections(store: &mut DataStore) {
    list(
        store,
        "gallery.export_columns",
        [item("name", "File"), item("status", "Status")],
    );
    for (path, rows) in [
        (
            "gallery.exports",
            [
                ("review", "Review.png", "Ready"),
                ("draft", "Draft.jpeg", "Saved"),
            ],
        ),
        (
            "gallery.older_exports",
            [
                ("cover", "Cover.png", "Ready"),
                ("detail", "Detail.jpeg", "Saved"),
            ],
        ),
    ] {
        list(
            store,
            path,
            rows.map(|(id, name, status)| {
                record([
                    ("id", text(id)),
                    (
                        "cells",
                        UiValue::List([item("name", name), item("status", status)].into()),
                    ),
                ])
            }),
        );
    }
}

fn seed_studio(store: &mut DataStore) {
    list(
        store,
        "gallery.dock_tabs",
        [
            ("scene", "Scene", true, "Close Scene"),
            ("timeline", "Timeline", false, ""),
        ]
        .map(|(id, label, closable, close_label)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("closable", closable.into()),
                ("close_label", text(close_label)),
            ])
        }),
    );
    list(
        store,
        "gallery.tools",
        [
            item("move", "Move"),
            item("rotate", "Rotate"),
            item("scale", "Scale"),
        ],
    );
    set(store, "gallery.active_tool", text("move"));
    list(store, "gallery.outliner_selection", [text("camera")]);
    if let Some(rows) = StoryFixture::StudioWorkspace.log_rows() {
        list(store, "gallery.log", rows);
    }
}

fn panel((id, label, content): (&str, &str, &str)) -> UiValue {
    record([
        ("id", text(id)),
        ("label", text(label)),
        ("content", text(content)),
    ])
}

fn item(id: &str, label: &str) -> UiValue {
    record([("id", text(id)), ("label", text(label))])
}

fn record(values: impl IntoIterator<Item = (&'static str, UiValue)>) -> UiValue {
    UiValue::Object(Arc::new(
        values
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    ))
}

fn text(value: &str) -> UiValue {
    UiValue::Str(Arc::from(value))
}

fn list(store: &mut DataStore, name: &str, values: impl IntoIterator<Item = UiValue>) {
    set(store, name, UiValue::List(values.into_iter().collect()));
}

fn set(store: &mut DataStore, name: &str, value: UiValue) {
    let path = store.path(name);
    let _ = store.set(path, value);
}
