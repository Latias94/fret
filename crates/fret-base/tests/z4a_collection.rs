use std::time::Duration;

use fret_base::{BaseRuntime, Collection, ControlId};
use fret_core::{InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, SeatId, UiTree};
use fret_core::{
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

struct Fixture {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
}

impl Fixture {
    fn new(body: &str) -> Self {
        let source = format!(
            "@fret(1)\nextern shown: Bool\nextern disabled: Bool\ntemplate Main {{ box {{ {body} }} }}"
        );
        Self::from_source(&source)
    }

    fn from_source(source: &str) -> Self {
        Self::with_values(source, &[])
    }

    fn with_values(source: &str, initial: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in initial {
            let path = store.path(name);
            assert!(store.set(path, value.clone()));
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut fixture = Self {
            tree,
            store,
            runtime,
            mount,
        };
        fixture.layout();
        fixture
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([400.0, 300.0]))
                .with_text(&mut TextLayoutCache::new(), 1.0),
        );
    }

    fn flush(&mut self) {
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
            .unwrap()
    }

    fn id(&self) -> ControlId {
        self.runtime.control(self.node("collection")).unwrap()
    }

    fn collection(&self) -> &Collection {
        self.runtime.collection(self.id()).unwrap()
    }

    fn focus(&mut self, key: &str) {
        assert!(self.tree.set_focus_in(self.mount.root(), self.node(key)));
    }

    fn key(&mut self, key: KeyCode) {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(key, Default::default()),
                repeat: false,
            },
            Default::default(),
        );
    }
}

const CONTROLLED_SELECT: &str = r#"
    select &collection {
        key: "collection"
        open <=> shown
        box &trigger @part(trigger) { key: "trigger"; width: 100px; height: 24px }
        box @part(content) {
            text @part(option) { key: "pecan"; item-key: "pecan"; value: "Pecan" }
            text @part(option) { key: "pine"; item-key: "pine"; value: "Pine" }
            text @part(option) { key: "iris"; item-key: "iris"; value: "Iris" }
        }
    }
"#;

#[test]
fn controlled_select_accumulates_typeahead_while_open_receipt_is_pending() {
    let mut fixture = Fixture::new(CONTROLLED_SELECT);
    let shown = fixture.store.path("shown");
    assert!(fixture.store.set(shown, false.into()));
    fixture.flush();
    fixture.focus("trigger");
    fixture.key(KeyCode::Character("p".into()));
    fixture
        .runtime
        .sample_timer_time(&fixture.tree, 100_000_000);
    fixture.key(KeyCode::Character("i".into()));
    let actions: Vec<_> = fixture
        .store
        .publish_frame(&mut fixture.tree, [])
        .unwrap()
        .into_actions()
        .collect();
    let [fret_core::UiAction::SetPath { source, tx, .. }] = actions.as_slice() else {
        panic!("expected one open request")
    };
    let occupant = fixture.tree.occupant_id(*source).unwrap();
    assert!(fixture.runtime.settle_collection_open_request(
        &fixture.tree,
        occupant,
        *tx,
        fret_data::frame::SettlementOutcome::Applied { revision: 1 },
    ));
    assert!(fixture.store.set(shown, true.into()));
    fixture.flush();
    assert_eq!(fixture.collection().highlighted_key(), Some("pine"));
}

#[test]
fn open_palette_switch_to_registered_results_uses_current_query() {
    let source = r#"
        @fret(1)
        extern authored: Bool
        template Main {
            state query: String = "pin"
            button &editor { key: "editor"; value: "Editor"; height: 24px }
            command_palette &collection {
                key: "collection"
                query: query
                authored-results: authored
                box &popup @part(content) {
                    key: "popup"
                    text_input &search @part(input) { key: "search"; value <=> query; height: 24px; width: 160px }
                    box @part(results) {
                        if (authored) {
                            text @part(option) { key: "authored"; item-key: "authored"; value: "Pine authored"; height: 24px }
                        }
                        text @part(option) { key: "command-slot"; height: 24px }
                    }
                }
            }
        }
    "#;
    let mut fixture = Fixture::with_values(source, &[("authored", true.into())]);
    let authored = fixture.store.path("authored");
    let action = fret_core::ActionId(91);
    fixture.tree.commands_mut().register(
        fret_core::CommandDescriptor::new(action, "Pine command")
            .with_enablement(|_, context, _| context.entity() == Some(&UiValue::I64(91))),
    );
    let editor = fixture.node("editor");
    fixture
        .tree
        .set_command_entity(editor, Some(UiValue::I64(91)));
    fixture.focus("editor");
    let id = fixture.id();
    assert!(fixture.runtime.open_collection(
        &mut fixture.tree,
        fixture.mount.root(),
        id,
        SeatId::PRIMARY,
    ));
    fixture.layout();
    assert_eq!(fixture.collection().highlighted_key(), Some("authored"));
    assert!(fixture.collection().command_results().is_empty());
    assert!(fixture.store.set(authored, false.into()));
    fixture.flush();
    assert_eq!(fixture.collection().filter_query(), "pin");
    assert!(fixture.collection().open_state(&fixture.tree).presented);
    assert_eq!(fixture.collection().command_results().len(), 1);
    assert_eq!(fixture.collection().command_results()[0].action, action);
    assert_eq!(
        fixture.collection().command_results()[0].availability,
        fret_core::CommandAvailability::Enabled
    );
    assert_eq!(fixture.collection().active_index(), Some(0));
    assert_eq!(
        fixture
            .tree
            .semantic_node(fixture.node("search"))
            .unwrap()
            .active_descendant,
        Some(fixture.node("command-slot"))
    );
}

#[test]
fn combobox_enter_uses_eligible_fallback_after_cursor_item_is_disabled() {
    let mut fixture = Fixture::new(
        r#"
        combobox &collection {
            key: "collection"
            default-value: null
            text_input &search @part(input) { key: "search"; height: 24px; width: 160px }
            box &popup @part(content) {
                text @part(option) { key: "aster"; item-key: "aster"; value: "Aster"; height: 24px }
                text @part(option) { key: "birch"; item-key: "birch"; value: "Birch"; disabled: disabled; height: 24px }
            }
        }
    "#,
    );
    let disabled = fixture.store.path("disabled");
    assert!(fixture.store.set(disabled, false.into()));
    fixture.flush();
    let id = fixture.id();
    fixture.focus("search");
    assert!(fixture.runtime.open_collection(
        &mut fixture.tree,
        fixture.mount.root(),
        id,
        SeatId::PRIMARY,
    ));
    fixture.layout();
    fixture.focus("search");
    fixture.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(fixture.collection().highlighted_key(), Some("birch"));
    assert!(fixture.store.set(disabled, true.into()));
    fixture.flush();
    assert_eq!(fixture.collection().highlighted_key(), Some("aster"));
    assert_eq!(
        fixture
            .tree
            .semantic_node(fixture.node("search"))
            .unwrap()
            .active_descendant,
        Some(fixture.node("aster"))
    );
    fixture.key(KeyCode::Enter);
    assert_eq!(
        fixture.runtime.state(id).unwrap().accepted_value(),
        &UiValue::from("aster")
    );
}

#[test]
fn decomposed_hangul_prefix_matches_a_composed_label() {
    let mut typeahead = fret_base::Typeahead::default();
    assert!(typeahead.push(Duration::ZERO, "\u{1112}\u{1161}\u{11ab}"));
    assert_eq!(typeahead.find(1, None, |_| Some("한글")), Some(0));
}

#[test]
fn authored_palette_enter_activates_the_projected_fallback() {
    let mut fixture = Fixture::from_source(
        r#"
        @fret(1)
        extern disabled: Bool
        action select(String) = "select"
        template Main {
            box {
                button { key: "editor"; width: 80px; height: 24px }
                command_palette { key: "collection"; authored-results: true
                    box @part(content) {
                        text_input @part(input) { key: "search"; width: 160px; height: 24px }
                        box @part(results) {
                            button @part(option) { key: "aster"; item-key: "aster"; value: "Aster"; height: 24px; on click => emit select("aster") }
                            button @part(option) { key: "birch"; item-key: "birch"; value: "Birch"; height: 24px; disabled: disabled; on click => emit select("birch") }
                        }
                    }
                }
            }
        }
    "#,
    );
    let disabled = fixture.store.path("disabled");
    assert!(fixture.store.set(disabled, false.into()));
    fixture.flush();
    fixture.focus("editor");
    let id = fixture.id();
    assert!(fixture.runtime.open_collection(
        &mut fixture.tree,
        fixture.mount.root(),
        id,
        SeatId::PRIMARY
    ));
    fixture.layout();
    fixture.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(fixture.collection().highlighted_key(), Some("birch"));
    assert!(fixture.store.set(disabled, true.into()));
    fixture.flush();
    assert_eq!(fixture.collection().highlighted_key(), Some("aster"));
    assert_eq!(
        fixture
            .tree
            .semantic_node(fixture.node("search"))
            .unwrap()
            .active_descendant,
        Some(fixture.node("aster"))
    );
    fixture.key(KeyCode::Enter);
    let actions: Vec<_> = fixture
        .store
        .publish_frame(&mut fixture.tree, [])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [fret_core::UiAction::Trigger { payload: Some(payload), .. }] if payload.as_str() == Some("aster"))
    );
}
