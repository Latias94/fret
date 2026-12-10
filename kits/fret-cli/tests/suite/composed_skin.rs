use accesskit_consumer::{NodeRef, Tree};
use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{NodeId as AccessId, Role, TreeId},
};
use fret_base::{BaseRuntime, CONTROL_TAGS, WriteOutcome};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId,
    UiAction, UiTree, UiValue,
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    patch::{MountOptions, MountedBlueprint},
};
use fret_table::{ColumnDef, DATA_TABLE_TAG, Row, TableRowKey, Tables, WindowRequest};

struct Cabinet {
    tree: UiTree,
    store: DataStore,
    controls: BaseRuntime,
    mount: MountedBlueprint,
    tables: Tables,
    text: TextLayoutCache,
    bridge: Accessibility,
}

impl Cabinet {
    fn new() -> Self {
        let mut assets = MemoryAssetProvider::default();
        assets
            .insert(
                "main.fret",
                AssetBytes::Static(include_bytes!("../fixtures/composed_skin/main.fret")),
            )
            .unwrap();
        assets
            .insert(
                "cabinet.fret",
                AssetBytes::Static(include_bytes!("../fixtures/composed_skin/cabinet.fret")),
            )
            .unwrap();
        let uri = AssetUri::new("main.fret").unwrap();
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
            panic!("composed skin is pending");
        };

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let band = store.path("receiver.band");
        assert!(store.set(band, "longwave".into()));
        let tags = [CONTROL_TAGS, &[DATA_TABLE_TAG]].concat();
        let mount = blueprint
            .compile(&tags)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut controls = BaseRuntime::default();
        controls.attach(&mut tree, &mut store, &mount).unwrap();
        let mut tables = Tables::default();
        let delta = mount.take_delta(&mut store);
        tables.apply_delta(&mut tree, &store, Some(&mount), &delta, |_, _| {});
        let mut ui = Self {
            tree,
            store,
            controls,
            mount,
            tables,
            text: TextLayoutCache::new(),
            bridge: Accessibility::default(),
        };
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([320.0, 260.0])).with_text(&mut self.text, 1.0),
        );
        self.controls.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn press(&mut self, code: KeyCode) {
        assert!(
            self.controls
                .dispatch(
                    &mut self.tree,
                    &mut self.store,
                    self.mount.root(),
                    key(code),
                    Default::default(),
                )
                .consumed
        );
    }

    fn project(&mut self) -> Tree {
        self.layout();
        self.bridge.set_active(true);
        let [update]: [_; 1] = self
            .bridge
            .update(
                &self.tree,
                self.mount.root(),
                &mut self.text,
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0,
                },
            )
            .try_into()
            .unwrap();
        Tree::new(update, true)
    }

    fn access_id(&self, node: NodeId) -> AccessId {
        self.bridge.published_id(node).unwrap()
    }

    fn access<'a>(&self, projection: &'a Tree, node: NodeId) -> NodeRef<'a> {
        projection
            .state()
            .node_by_tree_local_id(self.access_id(node), TreeId::ROOT)
            .unwrap()
    }
}

fn key(code: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(code, Default::default()),
        repeat: false,
    }
}

#[test]
fn the_dial_with_projected_content_keeps_focus_and_writes_to_the_provided_extern() {
    let mut ui = Cabinet::new();
    let [picker, dial, options, shortwave] =
        ["band_picker", "frequency_dial", "band_options", "shortwave"].map(|key| ui.node(key));
    let band = ui.store.find_path("receiver.band").unwrap();
    assert_eq!(ui.tree.parent(ui.node("tuning_label")), Some(dial));
    assert_eq!(ui.mount.write_binding(picker, "value").unwrap().path, band);
    assert!(ui.tree.set_focus_in(ui.mount.root(), dial));
    ui.press(KeyCode::Enter);
    ui.layout();
    ui.press(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(ui.tree.focused(), Some(dial));

    let projection = ui.project();
    let combo = ui.access(&projection, dial);
    assert_eq!(combo.role(), Role::ComboBox);
    assert_eq!(combo.label().as_deref(), Some("Receiver band"));
    let [list]: [_; 1] = combo.controls().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!(list.role(), Role::ListBox);
    assert_eq!(list.locate().0, ui.access_id(options));
    let active = combo.active_descendant().unwrap();
    assert_eq!(active.role(), Role::ListBoxOption);
    assert_eq!(active.locate().0, ui.access_id(shortwave));
    assert_eq!(projection.state().focus_in_tree().locate(), combo.locate());
    assert_eq!(
        projection.state().focus().unwrap().locate(),
        active.locate()
    );

    ui.press(KeyCode::Enter);
    let actions = ui.store.drain_actions(&mut ui.tree);
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            tx: begin,
            ..
        },
        commit @ UiAction::SetPath {
            source,
            path,
            mode: EditMode::Absolute(value),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Keyboard,
            channel: None,
            tx,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected a keyboard selection edit, got {actions:?}");
    };
    assert_eq!(begin, tx);
    assert_eq!((*source, *path), (picker, band));
    assert_eq!(value.as_str(), Some("shortwave"));
    assert_eq!(
        ui.store.get(band).and_then(UiValue::as_str),
        Some("longwave")
    );

    let receipt = ui.controls.edit_key_for_action(commit).unwrap();
    assert!(ui.store.set(band, value.clone()));
    let revision = ui.store.revision(band).unwrap();
    assert!(ui.controls.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        receipt,
        WriteOutcome::Accepted {
            canonical: value.clone(),
            revision
        },
    ));
    ui.controls
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(
        ui.store.get(band).and_then(UiValue::as_str),
        Some("shortwave")
    );
    assert_eq!(ui.tree.focused(), Some(dial));
    assert!(
        ui.tree
            .semantic_node(dial)
            .unwrap()
            .active_descendant
            .is_none()
    );
}

#[test]
fn the_attached_table_exposes_rows_and_resolves_links_across_the_scoped_slot() {
    let mut ui = Cabinet::new();
    let [ledger, title, hint] = ["ledger", "ledger_title", "ledger_hint"].map(|key| ui.node(key));
    let table = ui
        .tables
        .get_mut(ledger)
        .expect("table attached from mount delta");
    assert_eq!(table.table.row_height(), 26.0);
    table
        .table
        .set_columns(vec![ColumnDef::new("signal", 220.0)])
        .unwrap();
    table
        .table
        .set_rows(vec![Row::new("Beacon"), Row::new("Weather")])
        .unwrap();
    let request = WindowRequest {
        viewport: [220.0, 72.0],
        ..Default::default()
    };
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    let [beacon, weather] =
        ["Beacon", "Weather"].map(|key| table.row_node(&TableRowKey::Data(key.into())).unwrap());
    ui.layout();
    assert!(ui.tree.set_focus_in(ui.mount.root(), beacon));

    let table = ui.tables.get_mut(ledger).unwrap();
    assert!(table.handle_row_key(
        &mut ui.tree,
        &window,
        &key(KeyCode::Arrow(NavDirection::Down))
    ));
    let scroll = table.take_scroll_request().unwrap_or_default();
    let window = table.table.window(WindowRequest {
        scroll: [0.0, scroll],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    assert!(table.table.row_selection().contains("Weather"));
    assert_eq!(ui.tree.focused(), Some(weather));

    let projection = ui.project();
    let projected_table = ui.access(&projection, ledger);
    assert_eq!(projected_table.role(), Role::Table);
    assert_eq!(projected_table.label().as_deref(), Some("Recorded signals"));
    assert_eq!(projected_table.data().labelled_by(), &[ui.access_id(title)]);
    assert_eq!(projected_table.data().described_by(), &[ui.access_id(hint)]);
    let row = ui.access(&projection, weather);
    assert_eq!(row.role(), Role::Row);
    assert_eq!(row.label().as_deref(), Some("Weather"));
    assert_eq!(row.is_selected(), Some(true));
    assert_eq!(projection.state().focus().unwrap().locate(), row.locate());
}
