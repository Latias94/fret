use fret_base::{
    COMMAND_PALETTE_OPTIONS_ADAPTER, CONTROL_TAGS, Collection, CollectionItem, ControlId,
};
use fret_core::{InputEvent, KeyCode, NavDirection, NodeEligibility, NodeId, SeatId, UiAction};
use fret_data::{
    DataStore, PathId, UiValue, ValueKey, parse_blueprint,
    patch::{
        MountedBlueprint, VirtualAdapterSnapshot, VirtualAdapters, VirtualItemKey, VirtualRowSize,
    },
};

use super::{
    FretTester, Observations, key, node,
    runner::{FrameAudit, STEP},
};
use crate::invariants::{assert_mount_invariants, assert_retained_topology};

const WINDOW: usize = 2;
const QUERIES: [&str; 4] = ["", "file", "edit", "unmatched"];
const COMMANDS: [(&str, &str); 6] = [
    ("open", "file: Open"),
    ("undo", "edit: Undo"),
    ("save", "file: Save"),
    ("cut", "edit: Cut"),
    ("close", "file: Close"),
    ("paste", "edit: Paste"),
];

const PALETTE: &str = r#"@fret(1)
extern query: String
action execute(Value)
template Palette {
    box {
        command_palette @virtual(adapter: "command-palette.options") {
            key: "palette"
            authored-results: true
            query: query
            box @part(content) {
                key: "content"
                width: 180px
                flex-direction: "column"
                text_input @part(input) { key: "query"; value <=> query using change; height: 24px }
                scroll_view @part(results) {
                    height: 48px
                    scroll-axis: "vertical"
                    for command @virtual(adapter: "command-palette.options", capacity: 2) {
                        box @part(option) {
                            item-key: command
                            height: 24px
                            on click => emit execute(command)
                        }
                    }
                }
            }
        }
    }
}
"#;

#[derive(Debug)]
pub(super) struct Palette {
    ui: FretTester,
    control: ControlId,
    input: NodeId,
    query: PathId,
    host_query: &'static str,
    ranked: Vec<&'static str>,
    revision: u64,
    window_start: usize,
}

impl Palette {
    pub(super) fn new() -> Self {
        let mut store = DataStore::new();
        let query = store.path("query");
        assert!(store.set(query, "".into()));
        let ranked: Vec<_> = COMMANDS.iter().map(|&(key, _)| key).collect();
        let mut adapters = VirtualAdapters::default();
        adapters
            .insert(COMMAND_PALETTE_OPTIONS_ADAPTER, snapshot(&ranked, 1, 0))
            .unwrap();
        let ui = FretTester::mount_with_virtual_adapters(
            parse_blueprint(PALETTE).unwrap(),
            "Palette",
            (240.0, 160.0),
            CONTROL_TAGS,
            store,
            Default::default(),
            adapters,
        )
        .unwrap();
        let control = ui.base.control(node(&ui, "palette")).unwrap();
        let input = node(&ui, "query");
        let mut palette = Self {
            ui,
            control,
            input,
            query,
            host_query: "",
            ranked: Vec::new(),
            revision: 1,
            window_start: 0,
        };
        palette.rank(0);
        palette
    }

    pub(super) fn step(
        &mut self,
        mode: u8,
        frames: &mut FrameAudit<'_>,
        observed: &mut Observations,
    ) {
        frames.at("virtual command palette input");
        let pending = self
            .collection()
            .pending_reveal_row_key(&self.ui.tree)
            .cloned();
        let can_execute = mode % 10 == 9
            && pending.is_none()
            && self.ui.tree.focused() == Some(self.input)
            && self.collection().open_state(&self.ui.tree).presented;
        let mut expect_readback = false;
        let arg = mode / 10;
        match mode % 10 {
            0 => {
                let root = self.ui.root();
                assert!(self.ui.base.open_collection(
                    &mut self.ui.tree,
                    root,
                    self.control,
                    SeatId::PRIMARY
                ));
            }
            1 => {
                let text = ["f", "e", "x"][usize::from(arg % 3)];
                self.ui.dispatch_raw(InputEvent::TextCommit(text.into()));
            }
            2 => {
                self.host_query = QUERIES[usize::from(arg) % QUERIES.len()];
                expect_readback = self.ui.store.set(self.query, self.host_query.into());
                let reranked = self.rank(usize::from(arg));
                observed.palette_query_reranks +=
                    usize::from(expect_readback && reranked && pending.is_some());
            }
            3 => {
                self.rank(usize::from(arg) + 1);
            }
            // A host scroll chooses the next window independently of its publication.
            4 => self.window_start = usize::from(arg) % self.ranked.len().max(1),
            5 => {
                self.ui.dispatch_raw(key(KeyCode::Arrow(NavDirection::Up)));
            }
            6 => {
                self.ui
                    .dispatch_raw(key(KeyCode::Arrow(NavDirection::Down)));
            }
            7 => self.reconcile(arg.is_multiple_of(2)),
            8 => {
                self.ui.dispatch_raw(key(KeyCode::Escape));
            }
            _ => {
                self.ui.dispatch_raw(key(KeyCode::Enter));
            }
        }

        let ranked = &self.ranked;
        // A ranking change can retire the controller's option before its slot is reconciled.
        frames.present_with(&mut self.ui, STEP, "virtual command palette frame", |ui| {
            assert_frame(ui, ranked);
        });
        let active = self.active_row();
        if expect_readback && self.collection().open_state(&self.ui.tree).presented {
            assert_eq!(self.collection().filter_query(), self.host_query);
            assert_eq!(self.collection().inline_input_value(), self.host_query);
        }
        let next_pending = self.collection().pending_reveal_row_key(&self.ui.tree);
        if let Some(next) = next_pending {
            let next_key = next.as_str().unwrap();
            assert!(
                self.ranked.contains(&next_key),
                "pending reveal for a removed command"
            );
            assert!(
                self.row_node(next_key).is_none(),
                "pending reveal already has a slot"
            );
            observed.palette_pending_reveals += usize::from(Some(next) != pending.as_ref());
        } else if mode % 10 == 7
            && let Some(pending) = &pending
            && active.is_some_and(|(key, _)| Some(key) == pending.as_str())
        {
            observed.palette_reconciled_reveals += 1;
        }

        let actions = self.ui.take_output().actions;
        let mut executions = actions.iter().filter_map(|action| match action {
            UiAction::Trigger {
                action,
                source,
                seat,
                payload,
                ..
            } => {
                assert_eq!(
                    self.ui.store.action_interner().resolve(*action),
                    Some("execute")
                );
                assert_eq!(*seat, SeatId::PRIMARY);
                Some((payload.as_ref().and_then(UiValue::as_str).unwrap(), *source))
            }
            _ => None,
        });
        let executed = executions.next();
        assert_eq!(executions.next(), None, "one Enter executed twice");
        if let Some((key, source)) = executed {
            assert!(can_execute, "execution without a settled palette focus");
            assert!(
                self.ranked.contains(&key),
                "executed a filtered command: {key:?}"
            );
            assert_eq!(
                self.row_node(key),
                Some(source),
                "execution from a stale slot"
            );
            observed.palette_executions += 1;
        } else if mode % 10 == 9 && pending.is_some() {
            observed.palette_blocked_enters += 1;
        }
    }

    fn collection(&self) -> &Collection {
        self.ui.base.collection(self.control).unwrap()
    }

    fn rank(&mut self, rotation: usize) -> bool {
        let mut commands: Vec<_> = COMMANDS
            .into_iter()
            .filter(|(_, label)| label.starts_with(self.host_query))
            .collect();
        let len = commands.len();
        commands.rotate_left(rotation % len.max(1));
        let ranked: Vec<_> = commands.iter().map(|&(key, _)| key).collect();
        let changed = ranked != self.ranked;
        assert!(
            self.ui.base.set_collection_items_by_key(
                &mut self.ui.tree,
                self.control,
                commands
                    .into_iter()
                    .map(|(key, label)| CollectionItem::new_typed(key, label))
                    .collect(),
            )
        );
        self.ranked = ranked;
        self.window_start = self.window_start.min(len.saturating_sub(WINDOW));
        changed
    }

    fn reconcile(&mut self, reveal: bool) {
        if reveal && let Some(index) = self.collection().pending_focus_index(&self.ui.tree) {
            self.window_start = index;
        }
        self.revision += 1;
        let window = snapshot(&self.ranked, self.revision, self.window_start);
        self.ui
            .with_mount(|_, _, _, mount| {
                mount.set_virtual_adapter(COMMAND_PALETTE_OPTIONS_ADAPTER, window)
            })
            .unwrap()
            .unwrap();
    }

    fn active_row(&self) -> Option<(&'static str, NodeId)> {
        let collection = self.collection();
        let descendant = self
            .ui
            .tree
            .semantic_node(self.input)
            .and_then(|node| node.active_descendant);
        let expected = collection
            .open_state(&self.ui.tree)
            .presented
            .then(|| {
                let index = collection.active_index()?;
                let key = self.ranked[index];
                assert_eq!(collection.highlighted_key(), Some(key));
                Some((key, self.row_node(key)?))
            })
            .flatten();
        assert_eq!(
            descendant,
            expected.map(|(_, node)| node),
            "active descendant names a stale command slot"
        );
        expected
    }

    fn row_node(&self, key: &str) -> Option<NodeId> {
        let mount = self.ui.mounted().unwrap();
        mount.live_nodes().find(|&node| {
            mount.part(node) == Some("option")
                && NodeEligibility::projects_semantics(self.ui.tree.semantic_flags(node))
                && option_key(&self.ui, mount, node) == key
        })
    }
}

fn assert_frame(ui: &FretTester, ranked: &[&str]) {
    let mount = ui.mounted().unwrap();
    assert_retained_topology(&ui.tree);
    assert_mount_invariants(&ui.tree, mount);
    for node in mount
        .live_nodes()
        .filter(|&node| mount.part(node) == Some("option"))
    {
        let key = option_key(ui, mount, node);
        if NodeEligibility::projects_semantics(ui.tree.semantic_flags(node)) {
            assert!(
                ranked.contains(&key),
                "filtered command {key:?} is still visible"
            );
        }
    }
}

fn option_key<'a>(ui: &FretTester, mount: &'a MountedBlueprint, node: NodeId) -> &'a str {
    let lease = mount
        .virtual_row_lease_for_node(&ui.tree, node)
        .expect("retained option lease");
    assert!(mount.accepts_virtual_row_lease(&ui.tree, lease));
    let Some(VirtualItemKey::Row(ValueKey::Str(key))) =
        mount.virtual_item_key(&ui.tree, lease.occupant().node)
    else {
        panic!("option must have a string business key: {lease:?}");
    };
    assert_eq!(
        mount
            .active_prop(&ui.store, node, "item-key")
            .as_ref()
            .and_then(UiValue::as_str),
        Some(key.as_ref())
    );
    key
}

fn snapshot(ranked: &[&str], revision: u64, start: usize) -> VirtualAdapterSnapshot {
    let start = start.min(ranked.len().saturating_sub(WINDOW));
    VirtualAdapterSnapshot::new(
        1,
        revision,
        ranked
            .iter()
            .map(|&key| (ValueKey::Str(key.into()), UiValue::from(key)))
            .collect(),
        start..(start + WINDOW).min(ranked.len()),
        VirtualRowSize::Fixed(24.0),
    )
    .unwrap()
}
