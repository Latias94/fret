use std::sync::Arc;

use fret_base::{RowKey, TreeRow};
use fret_data::{ActionId, DataStore, MountId, PathId, UiValue};

const OUTLINER: [(u64, &str, &str, Option<u64>); 4] = [
    (1, "scene", "Scene root", None),
    (2, "camera", "Camera Rig", Some(1)),
    (3, "key", "Key light", Some(1)),
    (4, "stage", "Stage", Some(1)),
];
const CAMERA_KEY: u64 = OUTLINER[1].0;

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
            (Self::AppCraft, "gallery.menu.select") => {
                let Some(&UiValue::U64(key)) = payload else {
                    return;
                };
                ("menu_selection", UiValue::U64(key))
            }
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
            OUTLINER.map(|(_, key, label, parent)| {
                let mut row = TreeRow::new(key, label);
                row.expanded = parent.is_none();
                row.parent = parent
                    .and_then(|parent| OUTLINER.iter().find(|row| row.0 == parent))
                    .map(|row| row.1.into());
                row
            })
        })
    }

    /// Supplies rows for the v1 `List<RowKey>` selection binding.
    pub fn outliner_rows_by_key(self) -> Option<[TreeRow<RowKey>; 4]> {
        (self == Self::StudioWorkspace).then(|| {
            OUTLINER.map(|(key, _, label, parent)| {
                let mut row = TreeRow::new_typed(key, label);
                row.expanded = parent.is_none();
                row.parent = parent.map(RowKey::Uint);
                row
            })
        })
    }

    pub fn log_rows(self) -> Option<[UiValue; 3]> {
        (self == Self::StudioWorkspace).then(|| {
            [
                (1, "09:41:02", 0, "Info", "Scene loaded"),
                (2, "09:41:03", 1, "Warn", "Texture pack offline"),
                (3, "09:41:04", 0, "Info", "Using local preview"),
            ]
            .map(|(id, time, level, level_label, message)| {
                record([
                    ("id", UiValue::U64(id)),
                    ("time", text(time)),
                    ("level", UiValue::U64(level)),
                    ("level_label", text(level_label)),
                    ("message", text(message)),
                    ("repeats", UiValue::I64(1)),
                    ("detail", text("")),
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
                UiValue::F64(if self.opening { 1.0 } else { 0.0 }),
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
            (1, "Draft", false),
            (2, "Balanced", false),
            (3, "High", false),
            (4, "Ultra", true),
        ]
        .map(|(id, label, disabled)| {
            record([
                ("id", UiValue::U64(id)),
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
    StoryMotion::default().publish(store);
    list(
        store,
        "gallery.menu_items",
        [
            menu_item(1, "Duplicate", [("shortcut", text("D"))]),
            menu_item(2, "", [("separator", true.into())]),
            menu_item(3, "Include grid", [("default_checked", false.into())]),
            menu_item(
                4,
                "Export",
                [(
                    "items",
                    UiValue::List([menu_item(5, "PNG", []), menu_item(6, "JPEG", [])].into()),
                )],
            ),
            menu_item(7, "Archive", [("disabled", true.into())]),
        ],
    );
    list(
        store,
        "gallery.accordion",
        [
            (
                3,
                "Export options",
                "PNG previews use the current display profile.",
            ),
            (
                4,
                "Metadata",
                "The project name is added to exported previews.",
            ),
        ]
        .map(|entry| record(panel_fields(entry))),
    );
}

fn seed_tabs(store: &mut DataStore) {
    list(
        store,
        "gallery.tabs",
        [
            (
                1,
                "Overview",
                "Inspect the current project and its recent exports.",
            ),
            (2, "History", "Review changes to your workspace."),
        ]
        .map(|entry| {
            record(
                panel_fields(entry)
                    .into_iter()
                    .chain([("closable", false.into())]),
            )
        }),
    );
}

fn seed_collections(store: &mut DataStore) {
    list(
        store,
        "gallery.export_columns",
        [item(4, "File"), item(5, "Format"), item(6, "Status")],
    );
    for (path, rows) in [
        (
            "gallery.exports",
            [
                (1, "Review.png", "PNG", "Ready"),
                (2, "Draft.jpeg", "JPEG", "Saved"),
            ],
        ),
        (
            "gallery.older_exports",
            [
                (3, "Cover.png", "PNG", "Ready"),
                (4, "Detail.jpeg", "JPEG", "Saved"),
            ],
        ),
    ] {
        list(
            store,
            path,
            rows.map(|(id, name, format, status)| {
                record([
                    ("id", UiValue::U64(id)),
                    (
                        "cells",
                        UiValue::List([item(4, name), item(5, format), item(6, status)].into()),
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
            (1, "Scene", true, Some("Close Scene")),
            (2, "Timeline", false, None),
        ]
        .map(|(id, label, closable, close_label)| {
            record([
                ("id", UiValue::U64(id)),
                ("label", text(label)),
                ("dirty", false.into()),
                ("closable", closable.into()),
                ("close_label", close_label.map_or(UiValue::Null, text)),
                ("disabled", false.into()),
                ("reorder_target", UiValue::Null),
            ])
        }),
    );
    list(
        store,
        "gallery.tools",
        [(3, "Move"), (4, "Rotate"), (5, "Scale")].map(|(id, label)| {
            record([
                ("id", UiValue::U64(id)),
                ("label", text(label)),
                ("icon", UiValue::Null),
                ("shortcut", UiValue::Null),
                ("checked", UiValue::Null),
                ("disabled", false.into()),
            ])
        }),
    );
    set(store, "gallery.active_tool", UiValue::U64(3));
    list(
        store,
        "gallery.outliner_selection",
        [UiValue::U64(CAMERA_KEY)],
    );
    if let Some(rows) = StoryFixture::StudioWorkspace.log_rows() {
        list(store, "gallery.log", rows);
    }
}

fn menu_item(
    id: u64,
    label: &str,
    overrides: impl IntoIterator<Item = (&'static str, UiValue)>,
) -> UiValue {
    record(
        [
            ("id", UiValue::U64(id)),
            ("label", text(label)),
            ("shortcut", UiValue::Null),
            ("icon", UiValue::Null),
            ("variant", text("default")),
            ("disabled", false.into()),
            ("checked", UiValue::Null),
            ("default_checked", UiValue::Null),
            ("group", UiValue::Null),
            ("kind", text("item")),
            ("separator", false.into()),
            ("close_on_select", UiValue::Null),
            ("items", UiValue::List([].into())),
        ]
        .into_iter()
        .chain(overrides),
    )
}

fn panel_fields((id, label, content): (u64, &str, &str)) -> [(&'static str, UiValue); 4] {
    [
        ("id", UiValue::U64(id)),
        ("label", text(label)),
        ("disabled", false.into()),
        ("content", text(content)),
    ]
}

fn item(id: u64, label: &str) -> UiValue {
    record([("id", UiValue::U64(id)), ("label", text(label))])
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
