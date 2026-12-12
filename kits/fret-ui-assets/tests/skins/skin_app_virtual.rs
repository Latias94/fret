use std::{ops::Range, sync::Arc};

use fret_base::{
    AUTOCOMPLETE_OPTIONS_ADAPTER, BaseRuntime, COMBOBOX_OPTIONS_ADAPTER,
    COMMAND_PALETTE_OPTIONS_ADAPTER, CONTROL_TAGS, CollectionItem, ControlId, PartId, RowKey,
    SELECT_OPTIONS_ADAPTER,
};
use fret_core::{
    InputEvent, NavDirection, NodeId, UiTree,
    input::{KeyCode, KeyStroke},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiBlueprint, UiValue, ValueKey,
    patch::{
        EnvironmentScope, MountOptions, MountedBlueprint, VirtualAdapterError, VirtualAdapters,
        VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualItemKey, VirtualKeyOracle,
        VirtualRevision, VirtualWindowItem, VirtualWindowSnapshot,
    },
};
use fret_tooling::{
    DocumentIndex, catalog::TagScope, check_blueprint, source_diagnostics,
    standard_descriptor_catalog,
};
use fret_ui_assets::BuiltinAssetProvider;

use super::common::record;

const STORY: &str = "@fret_ui/stories/src/app/virtual_collections.fret";
const ROW_COUNT: usize = 1_000;
const KEY_BASE: u64 = 1 << 53;
const OVERSCAN: usize = 4;

struct Specimen {
    adapter: &'static str,
    tag: &'static str,
    opener: &'static str,
    owner: &'static str,
    selection: &'static str,
}

const SPECIMENS: [Specimen; 4] = [
    Specimen {
        adapter: COMBOBOX_OPTIONS_ADAPTER,
        tag: "combobox",
        opener: "trigger",
        owner: "input",
        selection: "project",
    },
    Specimen {
        adapter: AUTOCOMPLETE_OPTIONS_ADAPTER,
        tag: "autocomplete",
        opener: "input",
        owner: "input",
        selection: "search",
    },
    Specimen {
        adapter: SELECT_OPTIONS_ADAPTER,
        tag: "select",
        opener: "trigger",
        owner: "trigger",
        selection: "workspace",
    },
    Specimen {
        adapter: COMMAND_PALETTE_OPTIONS_ADAPTER,
        tag: "command_palette",
        opener: "trigger",
        owner: "input",
        selection: "command",
    },
];

#[derive(Debug)]
struct Keys(VirtualRevision);

impl VirtualKeyOracle for Keys {
    fn revision(&self) -> VirtualRevision {
        self.0
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok((index < ROW_COUNT).then(|| ValueKey::U64(key(index))))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        let ValueKey::U64(key) = *key else {
            return Ok(None);
        };
        Ok(key
            .checked_sub(KEY_BASE)
            .filter(|&index| index < ROW_COUNT as u64)
            .map(|index| index as usize))
    }
}

fn key(index: usize) -> u64 {
    KEY_BASE + index as u64
}

fn label(index: usize) -> String {
    format!("Project {index:04}")
}

fn window(
    specimen: &Specimen,
    revision: u64,
    visible: Range<usize>,
    pin_payloads: &[usize],
) -> VirtualWindowSnapshot {
    let revision = VirtualRevision {
        generation: 1,
        revision,
    };
    let admitted = visible.start.saturating_sub(OVERSCAN)..(visible.end + OVERSCAN).min(ROW_COUNT);
    let items = admitted.chain(pin_payloads.iter().copied()).map(|row| {
        let common = [
            ("id", UiValue::U64(key(row))),
            ("label", label(row).into()),
            ("disabled", UiValue::Bool(row == 1)),
        ];
        let value = if specimen.tag == "command_palette" {
            let [id, label, disabled] = common;
            record([
                id,
                label,
                disabled,
                ("shortcut", "Ctrl+P".into()),
                ("detail", UiValue::Null),
            ])
        } else {
            record(common)
        };
        VirtualWindowItem {
            row,
            column: None,
            value,
            fields: vec![],
        }
    });
    VirtualWindowSnapshot::new(
        revision,
        Arc::new(Keys(revision)),
        VirtualAxisWindow {
            count: ROW_COUNT,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(28.0),
        },
        None,
        items,
    )
    .unwrap()
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
    viewport: ViewportMetrics,
}

impl Scene {
    fn new(blueprint: &UiBlueprint, virtualized: bool) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mut adapters = VirtualAdapters::default();
        if virtualized {
            let enabled = store.path("virtual_collections.enabled");
            assert!(store.set(enabled, true.into()));
            for specimen in &SPECIMENS {
                adapters
                    .insert(specimen.adapter, window(specimen, 1, 0..4, &[]))
                    .unwrap();
            }
        }
        let viewport = ViewportMetrics::new([480.0, 420.0]);
        let mount = blueprint
            .clone()
            .compile(CONTROL_TAGS)
            .unwrap()
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Story",
                MountOptions {
                    track_changes: true,
                    environment: EnvironmentScope::Initial(SurfaceEnvironment::new(
                        viewport, 1.0, 1.0,
                    )),
                    ..Default::default()
                },
                adapters,
            )
            .unwrap();
        base.attach(&mut tree, &mut store, &mount).unwrap();
        let mut scene = Self {
            tree,
            store,
            base,
            mount,
            viewport,
        };
        scene.settle();
        scene
    }

    fn part(&self, specimen: &Specimen, name: &'static str) -> NodeId {
        self.base
            .state(self.control(specimen))
            .unwrap()
            .part(PartId(name))
            .unwrap_or_else(|| panic!("missing {} {name} part", specimen.tag))
    }

    fn settle(&mut self) {
        let _ = self
            .store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap();
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.tree.layout(LayoutPass::new(self.viewport));
        self.base.sync_layout(&mut self.tree);
        self.tree.layout(LayoutPass::new(self.viewport));
    }

    fn press(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        for event in [
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
            InputEvent::KeyUp { stroke },
        ] {
            self.base.dispatch(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                event,
                Default::default(),
            );
        }
        self.settle();
    }

    fn open(&mut self, specimen: &Specimen) -> NodeId {
        let opener = self.part(specimen, specimen.opener);
        assert!(self.tree.set_focus_in(self.mount.root(), opener));
        self.press(if specimen.adapter == AUTOCOMPLETE_OPTIONS_ADAPTER {
            KeyCode::Arrow(NavDirection::Down)
        } else {
            KeyCode::Enter
        });
        let owner = self.part(specimen, specimen.owner);
        assert_eq!(self.tree.focused(), Some(owner), "{}", specimen.adapter);
        owner
    }

    fn control(&self, specimen: &Specimen) -> ControlId {
        let nodes = self
            .mount
            .live_nodes()
            .filter(|&node| self.mount.tag(node) == Some(specimen.tag));
        let controls: Vec<_> = nodes.filter_map(|node| self.base.control(node)).collect();
        let &[control] = controls.as_slice() else {
            panic!("expected one {} control, got {controls:?}", specimen.tag);
        };
        control
    }

    fn active_row(&self, owner: NodeId) -> NodeId {
        self.tree
            .semantic_node(owner)
            .unwrap()
            .active_descendant
            .unwrap()
    }

    fn selection(&self, specimen: &Specimen) -> &UiValue {
        let path = self.mount.state_path(None, specimen.selection).unwrap();
        self.store.get(path).unwrap()
    }

    fn virtual_rows(&self, id: ControlId) -> usize {
        self.base
            .state(id)
            .unwrap()
            .parts()
            .iter()
            .filter(|part| {
                self.mount
                    .virtual_row_lease(&self.tree, part.node)
                    .is_some()
            })
            .count()
    }
}

fn load(uri: &str) -> UiBlueprint {
    crate::package_fixtures::load(uri)
}

#[test]
fn app_collections_reveal_and_commit_a_key_outside_the_window() {
    let blueprint = load(STORY);
    for specimen in &SPECIMENS {
        let mut scene = Scene::new(&blueprint, true);
        let id = scene.control(specimen);
        assert_eq!(scene.virtual_rows(id), 4 + OVERSCAN, "{}", specimen.adapter);
        assert!(
            scene.base.set_collection_items_by_key(
                &mut scene.tree,
                id,
                (0..ROW_COUNT)
                    .map(|index| {
                        let mut item =
                            CollectionItem::new_typed(RowKey::from(key(index)), label(index));
                        item.disabled = index == 1;
                        item
                    })
                    .collect(),
            )
        );

        let owner = scene.open(specimen);
        let first = scene.active_row(owner);
        let first_key = VirtualItemKey::Row(ValueKey::U64(key(0)));
        assert_eq!(
            scene.mount.virtual_item_key(&scene.tree, first),
            Some(&first_key)
        );
        let first_occupant = scene.mount.virtual_row_lease(&scene.tree, first).unwrap();
        let pin = scene
            .mount
            .lease_virtual_key(specimen.adapter, first_key.clone())
            .unwrap()
            .unwrap();

        scene.press(KeyCode::Arrow(NavDirection::Down));
        let active_key = VirtualItemKey::Row(ValueKey::U64(key(2)));
        assert_eq!(
            scene
                .mount
                .virtual_item_key(&scene.tree, scene.active_row(owner)),
            Some(&active_key)
        );
        let target = ROW_COUNT - 1;
        let target_key = RowKey::from(key(target));
        if specimen.adapter == SELECT_OPTIONS_ADAPTER {
            scene.press(KeyCode::End);
        } else {
            assert!(
                scene.base.focus_collection_item_by_key(
                    &mut scene.tree,
                    scene.mount.root(),
                    id,
                    &target_key,
                    fret_core::SeatId::PRIMARY,
                ),
                "{}",
                specimen.adapter
            );
            scene.settle();
        }
        let collection = scene.base.collection(id).unwrap();
        assert_eq!(
            collection.pending_focus_index(&scene.tree),
            Some(target),
            "{}",
            specimen.adapter
        );
        assert_eq!(
            collection.pending_reveal_row_key(&scene.tree),
            Some(&target_key)
        );
        let before_reveal = scene.selection(specimen).clone();
        scene.press(KeyCode::Enter);
        assert_eq!(scene.selection(specimen), &before_reveal);

        let tail = target - 7..ROW_COUNT;
        assert!(
            scene
                .base
                .stage_collection_window(
                    &scene.tree,
                    &mut scene.mount,
                    id,
                    specimen.adapter,
                    window(specimen, 2, tail, &[0, 2]).with_persisted_keys([pin.clone()]),
                )
                .unwrap()
        );
        scene.settle();
        let viewport = scene.tree.parent(scene.active_row(owner)).unwrap();
        let snapshot = scene
            .mount
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .as_window()
            .unwrap();
        assert!(snapshot.persisted_keys().any(|key| key == &first_key));
        assert_eq!(
            scene
                .mount
                .resolve_virtual_key_lease(specimen.adapter, &pin)
                .unwrap(),
            Some((0, None))
        );
        assert!(
            scene
                .mount
                .accepts_virtual_row_lease(&scene.tree, first_occupant)
        );
        assert!((9 + OVERSCAN..=10 + OVERSCAN).contains(&scene.virtual_rows(id)));
        assert_eq!(
            scene
                .base
                .collection(id)
                .unwrap()
                .pending_focus_index(&scene.tree),
            None
        );
        assert_eq!(scene.tree.focused(), Some(owner));
        assert_eq!(
            scene
                .mount
                .virtual_item_key(&scene.tree, scene.active_row(owner)),
            Some(&VirtualItemKey::Row(ValueKey::U64(key(target)))),
        );
        scene.press(KeyCode::Enter);
        assert_eq!(
            scene.selection(specimen),
            &UiValue::U64(key(target)),
            "{}",
            specimen.adapter
        );
    }
}

#[test]
fn app_collections_keep_working_without_virtual_adapters() {
    let blueprint = load(STORY);
    for specimen in &SPECIMENS {
        let mut scene = Scene::new(&blueprint, false);
        let id = scene.control(specimen);
        assert!(
            scene
                .mount
                .live_nodes()
                .all(|node| scene.mount.virtual_viewport_snapshot(node).is_none())
        );
        assert_eq!(scene.virtual_rows(id), 0);
        scene.open(specimen);
        scene.press(KeyCode::Arrow(NavDirection::Down));
        scene.press(KeyCode::Enter);
        assert_eq!(
            scene.selection(specimen),
            &UiValue::U64(3),
            "{}: accepted={:?}, focus={:?}",
            specimen.adapter,
            scene.base.state(id).unwrap().accepted_value(),
            scene.tree.focused()
        );
    }
}

#[test]
fn app_virtual_collection_sources_have_no_diagnostics() {
    let files = [
        (
            "@fret_ui/app/components/combobox.fret",
            include_str!("../../../../registries/fret-ui-app/src/components/combobox.fret"),
        ),
        (
            "@fret_ui/app/components/select.fret",
            include_str!("../../../../registries/fret-ui-app/src/components/select.fret"),
        ),
        (
            "@fret_ui/app/components/command_palette.fret",
            include_str!("../../../../registries/fret-ui-app/src/components/command_palette.fret"),
        ),
        (
            STORY,
            include_str!("../../../../registries/stories/src/app/virtual_collections.fret"),
        ),
    ];
    let mut provider = BuiltinAssetProvider::new();
    let catalog = standard_descriptor_catalog();
    for (uri, source) in files {
        let index = DocumentIndex::new(uri, source);
        let diagnostics = source_diagnostics(&index, &catalog, &TagScope::default());
        assert!(diagnostics.is_empty(), "{uri}: {diagnostics:#?}");
    }
    let (module, diagnostics) = check_blueprint(&load(STORY), &mut provider, CONTROL_TAGS);
    let diagnostics: Vec<_> = diagnostics
        .iter()
        .filter(|issue| issue.code != "W149_LEGACY_STRING_SEMANTIC_RELATION")
        .map(|issue| issue.compact())
        .collect();
    assert!(
        module.is_some() && diagnostics.is_empty(),
        "{STORY}: {diagnostics:#?}"
    );
}
