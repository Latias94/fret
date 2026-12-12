use std::{sync::Arc, time::Duration};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{Accessibility, GraftTarget, accesskit};
use fret_core::{
    CommandDescriptor, InputEvent, KeyCode, NavDirection, NodeId, PseudoState, SeatId, UiAction,
    text::TextLayoutCache,
};
use fret_data::UiValue;
use fret_test::{FretTester, ddmin};

use super::common::key;

struct DiscardChanges;

impl TreeChangeHandler for DiscardChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Listbox,
    Select,
    Combobox,
    Autocomplete,
    Palette,
    StudioPalette,
}

impl Kind {
    fn parts(self, ui: &FretTester) -> (NodeId, NodeId) {
        let (tag, launcher, owner) = match self {
            Self::Listbox => {
                let node = node(ui, "custom_list");
                return (node, node);
            }
            Self::Select => ("select", "trigger", "trigger"),
            Self::Combobox => ("combobox", "trigger", "input"),
            Self::Autocomplete => ("autocomplete", "input", "input"),
            Self::Palette | Self::StudioPalette => ("command_palette", "trigger", "input"),
        };
        let state = ui
            .tree
            .node_ids()
            .filter_map(|node| ui.base.control(node).and_then(|id| ui.base.state(id)))
            .find(|state| state.spec().tag == tag)
            .unwrap();
        let part = |name| state.part(fret_base::PartId(name)).unwrap();
        (
            state
                .part(fret_base::PartId(launcher))
                .unwrap_or_else(|| part(owner)),
            part(owner),
        )
    }

    fn source(self, official: bool) -> String {
        if official && !matches!(self, Self::Listbox) {
            let (package, module, component, params, state) = match self {
                Self::Select => (
                    "app",
                    "select",
                    "Select",
                    "options: options, value <=> selected",
                    "state selected: RowKey? = null",
                ),
                Self::Combobox => (
                    "app",
                    "combobox",
                    "Combobox",
                    "items: options, value <=> selected",
                    "state selected: RowKey? = null",
                ),
                Self::Autocomplete => (
                    "app",
                    "combobox",
                    "Autocomplete",
                    "items: options, value <=> selected",
                    "state selected: RowKey? = null",
                ),
                Self::Palette => ("app", "command_palette", "CommandPalette", "", ""),
                Self::StudioPalette => (
                    "studio",
                    "command_palette",
                    "CommandPalette",
                    "open <=> open, query <=> query",
                    "",
                ),
                Self::Listbox => unreachable!(),
            };
            let options = if matches!(self, Self::Select | Self::Combobox | Self::Autocomplete) {
                r#"import { ChoiceItem } from "@fret_ui/app/components/select.fret"
extern readonly options: List<ChoiceItem>"#
            } else {
                ""
            };
            let theme = if package == "studio" {
                "studio_dark"
            } else {
                "dark"
            };
            let handlers = if matches!(self, Self::StudioPalette) {
                "{ on close => set open = false }"
            } else {
                ""
            };
            return format!(
                r#"@fret(1)
import {{ {component} }} from "@fret_ui/{package}/components/{module}.fret"
import {{ {theme} }} from "@fret_ui/{package}/themes/dark.fret"
{options}
export component Main() {{
    {state}
    state query: String = ""
    state open: Bool = false
    col(w: 100%, h: 100%) @theme(apply: {theme}) {{
        {component}({params}) {handlers}
        button(key: "after", a11y_label: "After", h: 24px)
    }}
}}
"#
            );
        }
        let rows = r#"
        text("Aster", key: "first", item_key: "first", h: 24px) as part option
        text("Birch", key: "blocked", item_key: "blocked", disabled: true, h: 24px) as part option
        text("Cedar", key: "last", item_key: "last", h: 24px) as part option
        "#;
        let input =
            r#"text_input(key: "search", a11y_label: "Search", h: 24px, w: 140px) as part input"#;
        let trigger = r#"frame(key: "launcher", a11y_label: "Open choices", h: 24px, w: 140px) as part trigger"#;
        let control = match self {
            Self::Listbox if official => format!(
                "listbox(key: \"custom_list\", a11y_label: \"Choices\") {{ col() as part content {{ {rows} }} }}"
            ),
            Self::Listbox => {
                format!("listbox(key: \"custom_list\", a11y_label: \"Choices\") {{ {rows} }}")
            }
            Self::Select => {
                format!("select() {{ {trigger}\n col() as part content {{ {rows} }} }}")
            }
            Self::Combobox => {
                format!("combobox() {{ {input}\n col() as part content {{ {rows} }} }}")
            }
            Self::Autocomplete => {
                format!("autocomplete() {{ {input}\n col() as part content {{ {rows} }} }}")
            }
            Self::Palette | Self::StudioPalette => format!(
                r#"command_palette() {{
        {trigger}
        col() as part content {{
            {input}
            col() as part results {{
                text("", h: 24px) as part option
                text("", h: 24px) as part option
                text("", h: 24px) as part option
            }}
        }}
    }}"#,
            ),
        };
        format!(
            r#"@fret(1)
export component Main() {{
    col(w: 100%, h: 100%) {{
        {control}
        button(key: "after", a11y_label: "After", h: 24px)
    }}
}}
"#
        )
    }
}

fn mount(kind: Kind, official: bool) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(&kind.source(official));
    let mut store = fret_data::DataStore::new();
    let options = store.path("options");
    let rows = [(1, "Aster", false), (2, "Birch", true), (3, "Cedar", false)].map(
        |(key, label, disabled)| {
            UiValue::Object(Arc::new(
                [
                    ("id".into(), UiValue::U64(key)),
                    ("label".into(), label.into()),
                    ("disabled".into(), UiValue::Bool(disabled)),
                ]
                .into_iter()
                .collect(),
            ))
        },
    );
    assert!(store.set(options, UiValue::List(rows.into())));
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Main",
        (520.0, 420.0),
        fret_base::CONTROL_TAGS,
        store,
    )
    .unwrap();
    for label in ["Aster", "Birch", "Cedar"] {
        let action = ui.store.action_interner_mut().intern(label);
        ui.tree.commands_mut().register(
            CommandDescriptor::new(action, label).with_enablement(move |_, _, _| label != "Birch"),
        );
    }
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.mounted()
        .unwrap()
        .live_nodes()
        .find(|&node| ui.tree.key(node) == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn update(
    bridge: &mut Accessibility,
    ui: &FretTester,
    text: &mut TextLayoutCache,
) -> Vec<accesskit::TreeUpdate> {
    bridge.update(
        &ui.tree,
        ui.root(),
        text,
        GraftTarget {
            tree_id: accesskit::TreeId::ROOT,
            scale: 1.0,
        },
    )
}

#[derive(Debug, Clone, Copy)]
enum UiOp {
    Next,
    Previous,
    First,
    Last,
    Filter,
    Accept,
    Escape,
    FocusLauncher,
    FocusOutside,
    Frame,
}

fn replay(
    kind: Kind,
    official: bool,
    operations: &[UiOp],
    check_commit: bool,
) -> Result<(), &'static str> {
    let mut ui = mount(kind, official);
    let (launcher, owner) = kind.parts(&ui);
    let root = ui.root();
    assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, launcher));
    let mut bridge = Accessibility::default();
    let mut text = TextLayoutCache::new();
    bridge.set_active(true);
    let initial = update(&mut bridge, &ui, &mut text).pop().unwrap();
    let mut consumer = Tree::new(initial, true);
    if matches!(kind, Kind::Listbox) {
        key(&mut ui, KeyCode::Home);
    } else if matches!(kind, Kind::Autocomplete) || matches!(kind, Kind::Combobox) && !official {
        key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    } else {
        key(&mut ui, KeyCode::Enter);
    }
    ui.pump(Duration::from_millis(200)).unwrap();
    for delta in update(&mut bridge, &ui, &mut text) {
        consumer.update_and_process_changes(delta, &mut DiscardChanges);
    }
    let active_label = |consumer: &Tree, bridge: &Accessibility| {
        let owner = consumer
            .state()
            .node_by_tree_local_id(bridge.published_id(owner)?, accesskit::TreeId::ROOT)?;
        owner.active_descendant()?.label()
    };
    if active_label(&consumer, &bridge).as_deref() != Some("Aster") {
        return Err("opening derives the same initial native highlight");
    }
    let control = ui
        .base
        .control(owner)
        .or_else(|| ui.base.part_owner(owner).map(|part| part.control))
        .unwrap();
    let palette = matches!(kind, Kind::Palette | Kind::StudioPalette);
    let cedar_action = ui.store.action_interner_mut().intern("Cedar");
    let cedar_key = if palette {
        UiValue::from(cedar_action.0.to_string())
    } else if official && !matches!(kind, Kind::Listbox) {
        UiValue::U64(3)
    } else {
        "last".into()
    };
    let popup = ui.tree.surface_layers(root).next().map(|layer| layer.root);
    if check_commit {
        assert_eq!(
            ui.tree.focused(),
            Some(owner),
            "{kind:?} official={official}"
        );
        assert_eq!(
            consumer
                .state()
                .focus()
                .and_then(|node| node.label())
                .as_deref(),
            Some("Aster")
        );
        assert!(
            ui.take_output().actions.is_empty(),
            "opening emitted a host action for {kind:?} official={official}"
        );
    }
    for operation in operations {
        match operation {
            UiOp::Next => {
                if check_commit && official && matches!(kind, Kind::Combobox) {
                    key(&mut ui, KeyCode::Arrow(NavDirection::Down));
                }
                key(&mut ui, KeyCode::Arrow(NavDirection::Down));
            }
            UiOp::Previous => key(&mut ui, KeyCode::Arrow(NavDirection::Up)),
            UiOp::First => key(&mut ui, KeyCode::Home),
            UiOp::Last => key(&mut ui, KeyCode::End),
            UiOp::Filter => {
                ui.dispatch(InputEvent::TextCommit("Ce".into()));
            }
            UiOp::Accept => {
                if check_commit
                    && !official
                    && let Some(popup) = popup
                {
                    ui.tree.set_exit_transition(popup, true);
                }
                key(&mut ui, KeyCode::Enter);
                if check_commit && official && matches!(kind, Kind::StudioPalette) {
                    ui.pump(Duration::ZERO).unwrap();
                }
                if check_commit {
                    let output = ui.take_output();
                    if palette {
                        let triggers: Vec<_> = output
                            .actions
                            .iter()
                            .filter(|action| matches!(action, UiAction::Trigger { .. }))
                            .collect();
                        assert!(
                            matches!(triggers.as_slice(), [UiAction::Trigger { action, source, .. }] if *action == cedar_action && *source == launcher),
                            "{kind:?} official={official}: unexpected actions {:?}, expected action={cedar_action:?} source={launcher:?}",
                            output.actions
                        );
                        if official && matches!(kind, Kind::StudioPalette) {
                            assert!(
                                output.actions.iter().all(|action| matches!(
                                    action,
                                    UiAction::Trigger { .. }
                                        | UiAction::SetPath {
                                            mode: fret_core::EditMode::Absolute(UiValue::Bool(
                                                false
                                            )),
                                            ..
                                        }
                                )),
                                "{kind:?} official={official}: unexpected non-close actions {:?}",
                                output.actions
                            );
                        } else {
                            assert_eq!(output.actions.len(), 1);
                        }
                    } else {
                        assert!(output.actions.is_empty());
                        assert_eq!(ui.base.state(control).unwrap().accepted_value(), &cedar_key);
                    }
                    assert!(
                        !ui.base
                            .collection(control)
                            .unwrap()
                            .open_state(&ui.tree)
                            .presented
                    );
                    assert_eq!(
                        ui.tree.focused(),
                        Some(launcher),
                        "{kind:?} official={official}"
                    );
                    if let Some(popup) = popup {
                        assert!(
                            ui.tree.pseudo_state(popup).contains(PseudoState::EXITING),
                            "{kind:?} official={official}"
                        );
                    }
                }
            }
            UiOp::Escape => key(&mut ui, KeyCode::Escape),
            UiOp::FocusLauncher => {
                if ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, launcher) {
                    match kind {
                        Kind::Listbox => key(&mut ui, KeyCode::Home),
                        Kind::Autocomplete => key(&mut ui, KeyCode::Arrow(NavDirection::Down)),
                        Kind::Combobox if !official => {
                            key(&mut ui, KeyCode::Arrow(NavDirection::Down));
                        }
                        _ => key(&mut ui, KeyCode::Enter),
                    }
                }
            }
            UiOp::FocusOutside => key(&mut ui, KeyCode::Tab),
            UiOp::Frame => {
                if check_commit
                    && !official
                    && let Some(popup) = popup
                {
                    ui.tree.finish_exit_transition(popup);
                }
            }
        }
        let elapsed = if check_commit && matches!(operation, UiOp::Frame) {
            250
        } else {
            16
        };
        ui.pump(Duration::from_millis(elapsed)).unwrap();
        for delta in update(&mut bridge, &ui, &mut text) {
            consumer.update_and_process_changes(delta, &mut DiscardChanges);
        }
        let native_owner = bridge.published_id(owner).and_then(|id| {
            consumer
                .state()
                .node_by_tree_local_id(id, accesskit::TreeId::ROOT)
        });
        let active = ui
            .tree
            .semantic_node(owner)
            .and_then(|node| node.active_descendant);
        let expected_active = active
            .map(|node| {
                bridge
                    .published_id(node)
                    .ok_or("current active row was not published")
            })
            .transpose()?;
        if native_owner
            .and_then(|owner| owner.active_descendant())
            .map(|node| node.locate().0)
            != expected_active
        {
            return Err("the live consumer follows or clears the current active row");
        }
        if active_label(&consumer, &bridge).as_deref() == Some("Birch") {
            return Err("disabled rows never receive the active descendant");
        }
        if check_commit {
            match operation {
                UiOp::Next => {
                    let active = active.unwrap_or_else(|| {
                        panic!("{kind:?} official={official} has no active descendant")
                    });
                    if let Some(key) = cedar_key.as_str() {
                        assert_eq!(ui.tree.state_attr(active, "data-key"), Some(key));
                    } else {
                        assert_eq!(
                            ui.mounted()
                                .unwrap()
                                .active_prop(&ui.store, active, "item-key"),
                            Some(cedar_key.clone())
                        );
                    }
                    assert_eq!(active_label(&consumer, &bridge).as_deref(), Some("Cedar"));
                    assert_eq!(ui.tree.focused(), Some(owner));
                    assert_eq!(
                        consumer.state().focus().map(|node| node.locate().0),
                        Some(bridge.published_id(active).unwrap())
                    );
                }
                UiOp::Frame => {
                    assert_eq!(ui.tree.focused(), Some(launcher));
                    assert_eq!(
                        consumer.state().focus().map(|node| node.locate().0),
                        Some(bridge.published_id(active.unwrap_or(launcher)).unwrap())
                    );
                    assert!(ui.take_output().actions.is_empty());
                    if let Some(popup) = popup {
                        assert!(!ui.tree.pseudo_state(popup).contains(PseudoState::EXITING));
                        assert!(!ui.tree.layers().contains(popup));
                        assert_eq!(active, None);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[test]
fn collections_replay_into_a_live_accesskit_consumer_on_two_skins() {
    const OPS: [UiOp; 10] = [
        UiOp::Next,
        UiOp::Previous,
        UiOp::Last,
        UiOp::First,
        UiOp::Filter,
        UiOp::Accept,
        UiOp::Escape,
        UiOp::FocusLauncher,
        UiOp::FocusOutside,
        UiOp::Frame,
    ];
    for kind in [
        Kind::Listbox,
        Kind::Select,
        Kind::Combobox,
        Kind::Autocomplete,
        Kind::Palette,
        Kind::StudioPalette,
    ] {
        for official in [false, true] {
            replay(
                kind,
                official,
                &[UiOp::Next, UiOp::Accept, UiOp::Frame],
                true,
            )
            .unwrap_or_else(|invariant| panic!("{kind:?} official={official}: {invariant}"));
            let mut seed = 173_u32;
            for _ in 0..4 {
                let operations: Vec<_> = (0..24)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        OPS[(seed >> 24) as usize % OPS.len()]
                    })
                    .collect();
                if let Err(invariant) = replay(kind, official, &operations, false) {
                    let minimal = ddmin(&operations, |candidate| {
                        replay(kind, official, candidate, false) == Err(invariant)
                    })
                    .unwrap();
                    panic!(
                        "{kind:?} official={official}: {invariant}; minimized operations: {minimal:?}"
                    );
                }
            }
        }
    }
}
