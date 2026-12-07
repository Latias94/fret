use fret_base::{
    BaseRuntime, Collection, CollectionItem, ControlId, ControlState, DismissReason, WriteOutcome,
    WriteRejection, fuzzy_match,
};
use fret_core::{
    ActionId, ChangeSource, CommandAvailability, CommandDescriptor, EditMode, EditPhase,
    InputEvent, InputResponse, KeyBinding, KeyChord, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeId, PointerButton, PointerId, SeatId, UiAction, UiTree,
    behaviors::Interaction,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{HasPopup, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, VirtualRowPool, parse_blueprint, patch::MountedBlueprint};
use smol_str::SmolStr;

#[derive(Clone, Copy)]
struct Skin {
    template: &'static str,
    control: &'static str,
    opener: &'static str,
    editor: &'static str,
    content: &'static str,
    results: &'static str,
    group: &'static str,
    rows: [&'static str; 4],
    prior: &'static str,
    class: &'static str,
    nested: bool,
}

const SKINS: [Skin; 2] = [
    Skin {
        template: "Beacon",
        control: "dial",
        opener: "knob",
        editor: "tuner",
        content: "channels",
        results: "matches",
        group: "band",
        rows: ["walk", "trunk", "branch", "canopy"],
        prior: "station",
        class: "polished",
        nested: false,
    },
    Skin {
        template: "Gallery",
        control: "index",
        opener: "latch",
        editor: "lookup",
        content: "drawer",
        results: "catalogue",
        group: "folio",
        rows: ["margin", "groove", "shelf", "panel"],
        prior: "workbench",
        class: "engraved",
        nested: true,
    },
];

impl Skin {
    fn source(self, kind: &str, properties: &str) -> String {
        let opener = match kind {
            "select" | "command_palette" => format!(
                r#"box &{0} @part(trigger) {{ key: "{0}"; width: 100px; height: 30px; aria-label: "Open" }}"#,
                self.opener
            ),
            _ => String::new(),
        };
        let editor = format!(
            r#"text_input &{0} @part(input) {{ key: "{0}"; height: 36px; width: 130px; aria-label: "Find" }}"#,
            self.editor
        );
        let outside = if matches!(kind, "combobox" | "autocomplete") {
            editor.as_str()
        } else {
            opener.as_str()
        };
        let mut rows = String::new();
        for (index, (key, label)) in [
            ("aster", "Aster"),
            ("birch", "Birch"),
            ("cedar", "Cedar"),
            ("cypress", "Cypress"),
        ]
        .into_iter()
        .enumerate()
        {
            let node = self.rows[index];
            let disabled = key == "birch";
            let row = if kind == "command_palette" {
                format!(
                    r#"box &{node} @part(option) {{
                        key: "{node}"
                        height: 32px
                        text("") @part(option-label)
                        text("") @part(shortcut)
                        text("") @part(disabled-reason)
                    }}"#
                )
            } else if self.nested {
                format!(
                    r#"box &{node} @part(option) {{
                        key: "{node}"
                        item-key: "{key}"
                        disabled: {disabled}
                        height: 32px
                        box {{ text("{label}") @part(option-label) }}
                    }}"#
                )
            } else {
                format!(
                    r#"text &{node}("{label}") @part(option) {{ key: "{node}"; item-key: "{key}"; disabled: {disabled}; height: 32px }}"#
                )
            };
            rows.push_str(&row);
            rows.push('\n');
        }
        if kind == "command_palette" {
            rows = format!(
                r#"{editor}
                box &{0} @part(results) {{ key: "{0}"; flex-direction: "column"; {rows} }}"#,
                self.results
            );
        } else {
            rows = format!(
                r#"box &{0} @part(group) {{ key: "{0}"; aria-label: "Plants"; flex-direction: "column"; {rows} }}"#,
                self.group
            );
        }
        let content = format!(
            r#"box &{0} @part(content) {{ key: "{0}"; flex-direction: "column"; width: 150px; {rows} }}"#,
            self.content
        );
        let body = if self.nested {
            format!("box {{ flex-direction: \"column\"; {outside}\nbox {{ {content} }} }}")
        } else {
            format!("{outside}\n{content}")
        };
        let Self {
            template,
            control,
            prior,
            class,
            ..
        } = self;
        format!(
            r#"
@fret(1)

template {template} {{
    box {{
        width: 440px
        height: 360px
        flex-direction: "column"
        box &{prior} {{
            key: "{prior}"
            focusable: true
            height: 26px
        }}
        {kind} &{control} {{
            key: "{control}"
            class: "{class}"
            {properties}
            width: 180px
            flex-direction: "column"
            {body}
        }}
    }}
}}
"#
        )
    }
}

struct Harness {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Harness {
    fn new(source: &str, template: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let selection = store.path("selection");
        assert!(store.set(selection, "aster".into()));
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                template,
                Default::default(),
            )
            .unwrap();
        let mut ui = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
        };
        ui.layout();
        ui
    }

    fn skin(skin: Skin, kind: &str, properties: &str) -> Self {
        Self::new(&skin.source(kind, properties), skin.template)
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([440.0, 360.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
            .unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.runtime.control(self.node(key)).unwrap()
    }

    fn collection(&self, skin: Skin) -> &Collection {
        self.runtime.collection(self.control(skin.control)).unwrap()
    }

    fn state(&self, skin: Skin) -> &ControlState {
        self.runtime.state(self.control(skin.control)).unwrap()
    }

    fn focus(&mut self, key: &str) {
        assert!(self.tree.set_focus_in(self.mount.root(), self.node(key)));
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn key(&mut self, key: KeyCode) {
        self.stroke(key, Modifiers::default());
    }

    fn stroke(&mut self, key: KeyCode, modifiers: Modifiers) {
        assert!(
            self.dispatch(InputEvent::KeyDown {
                stroke: KeyStroke::logical(key, modifiers),
                repeat: false,
            })
            .consumed
        );
    }

    fn pointer(&mut self, node: NodeId, down: bool) -> InputResponse {
        let bounds = self.tree.visual_bounds(node).unwrap();
        let point = [bounds.x + 4.0, bounds.y + 4.0];
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        self.dispatch(if down {
            InputEvent::PointerDown { id, point, button }
        } else {
            InputEvent::PointerUp { id, point, button }
        })
    }

    fn active(&self, owner: NodeId) -> Option<NodeId> {
        self.tree.semantic_node(owner).unwrap().active_descendant
    }
}

#[test]
fn listbox_groups_skip_disabled_and_multiselect_with_typeahead() {
    for skin in SKINS {
        let mut ui = Harness::skin(skin, "listbox", "multiple: true");
        let owner = ui.node(skin.control);
        let [aster, birch, cedar, cypress] = skin.rows.map(|key| ui.node(key));
        let list = ui.tree.semantic_node(owner).unwrap();
        assert_eq!(list.role, SemanticsRole::ListBox);
        assert!(list.multiselectable);
        assert_eq!(
            ui.tree.semantic_node(ui.node(skin.group)).unwrap().role,
            SemanticsRole::Group
        );
        assert!(
            ui.tree
                .semantic_flags(birch)
                .contains(SemanticsFlags::DISABLED)
        );
        ui.focus(skin.control);
        ui.key(KeyCode::Home);
        assert_eq!(ui.active(owner), Some(aster));
        ui.key(KeyCode::Space);
        ui.key(KeyCode::Arrow(NavDirection::Down));
        assert_eq!(ui.active(owner), Some(cedar));
        ui.key(KeyCode::Space);
        assert_eq!(
            ui.state(skin).accepted_value(),
            &UiValue::List(["aster".into(), "cedar".into()].into())
        );
        assert_eq!(ui.state(skin).reason(), fret_core::ChangeReason::StepKey);
        assert!(ui.pointer(cypress, true).consumed);
        assert!(ui.pointer(cypress, false).consumed);
        assert_eq!(
            ui.state(skin).reason(),
            fret_core::ChangeReason::TriggerToggle
        );
        assert!(ui.pointer(cypress, true).consumed);
        assert!(ui.pointer(cypress, false).consumed);
        assert!(
            ui.tree
                .semantic_flags(cedar)
                .contains(SemanticsFlags::SELECTED)
        );
        ui.key(KeyCode::Home);
        ui.key(KeyCode::Character("c".into()));
        assert_eq!(ui.active(owner), Some(cedar));
        ui.key(KeyCode::Character("c".into()));
        assert_eq!(ui.active(owner), Some(cypress));
        let _ = ui.tree.tick_caret(1.0);
        ui.key(KeyCode::Character("A".into()));
        assert_eq!(ui.active(owner), Some(aster));
        ui.stroke(
            KeyCode::Space,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert_eq!(ui.tree.focused(), Some(owner));
        assert_eq!(
            ui.state(skin).accepted_value(),
            &UiValue::List(["aster".into(), "cedar".into()].into())
        );
    }
}

#[test]
fn select_keeps_focus_and_popup_until_write_acceptance() {
    for skin in SKINS {
        let mut ui = Harness::skin(skin, "select", "value <=> selection");
        let opener = ui.node(skin.opener);
        let popup = ui.node(skin.content);
        let [aster, _, cedar, _] = skin.rows.map(|key| ui.node(key));
        ui.focus(skin.opener);
        ui.key(KeyCode::Enter);
        ui.layout();
        assert_eq!(ui.tree.state_attr(popup, "data-state"), Some("open"));
        ui.tree.set_exit_transition(popup, true);
        let semantics = ui.tree.semantic_node(opener).unwrap();
        assert_eq!(semantics.has_popup, Some(HasPopup::ListBox));
        assert_eq!(semantics.controls, [popup]);
        assert_eq!(semantics.active_descendant, Some(aster));
        assert!(semantics.flags.contains(SemanticsFlags::EXPANDED));
        assert!(ui.pointer(cedar, true).consumed);
        assert_eq!(ui.tree.focused(), Some(opener));
        assert!(ui.pointer(cedar, false).consumed);
        let first = ui.state(skin).edit_key().unwrap();
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(actions.iter().any(|action| matches!(action,
            UiAction::SetPath { mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Mouse, .. }
                if value.as_str() == Some("cedar") && ui.runtime.edit_key_for_action(action) == Some(first)
        )));
        assert!(ui.runtime.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            first,
            WriteOutcome::Rejected(WriteRejection {
                code: "locked".into(),
                message: "Selection locked".into(),
            })
        ));
        assert!(ui.collection(skin).open_state(&ui.tree).presented);
        assert_eq!(ui.tree.focused(), Some(opener));
        assert_eq!(ui.state(skin).accepted_value().as_str(), Some("aster"));
        assert_eq!(
            ui.state(skin).draft_value().and_then(UiValue::as_str),
            Some("cedar")
        );
        ui.key(KeyCode::Escape);
        let attempt = ui.tree.drain_dismiss_attempts().next().unwrap();
        assert_eq!(
            (attempt.root, attempt.reason),
            (popup, DismissReason::Escape)
        );
        assert!(
            ui.runtime
                .resolve_collection_dismissal(&mut ui.tree, &ui.store, attempt, false)
        );
        assert!(ui.collection(skin).open_state(&ui.tree).presented);
        ui.key(KeyCode::Enter);
        let retry = ui.state(skin).edit_key().unwrap();
        assert_ne!(retry, first);
        assert!(ui.runtime.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            retry,
            WriteOutcome::Accepted {
                canonical: "cedar".into(),
                revision: 7,
            }
        ));
        assert_eq!(ui.state(skin).accepted_value().as_str(), Some("cedar"));
        assert!(!ui.collection(skin).open_state(&ui.tree).presented);
        assert!(
            ui.tree
                .pseudo_state(popup)
                .contains(fret_core::PseudoState::EXITING)
        );
        assert_eq!(ui.tree.state_attr(opener, "data-state"), Some("closed"));
        assert!(!ui.tree.eligibility(popup).is_focus_eligible());
        ui.tree.finish_exit_transition(popup);
        let _ = ui.tree.tick_animations(0.0);
        assert!(!ui.tree.layers().contains(popup));
        assert_eq!(ui.tree.focused(), Some(opener));
        assert_eq!(ui.active(opener), None);
    }
}

#[test]
fn multiple_select_stays_open_and_an_anchor_click_toggles_it() {
    for skin in SKINS {
        let mut ui = Harness::skin(skin, "select", "multiple: true");
        let opener = ui.node(skin.opener);
        let popup = ui.node(skin.content);
        assert!(ui.pointer(opener, true).consumed);
        assert!(ui.pointer(opener, false).consumed);
        ui.layout();
        assert!(ui.tree.semantic_node(popup).unwrap().multiselectable);
        ui.key(KeyCode::Space);
        ui.key(KeyCode::Character("c".into()));
        ui.key(KeyCode::Enter);
        assert_eq!(
            ui.state(skin).accepted_value(),
            &UiValue::List(["aster".into(), "cedar".into()].into())
        );
        assert!(ui.collection(skin).open_state(&ui.tree).presented);
        assert!(ui.pointer(opener, true).consumed);
        assert!(ui.pointer(opener, false).consumed);
        assert!(!ui.collection(skin).open_state(&ui.tree).presented);
        assert!(ui.tree.drain_dismiss_attempts().next().is_none());
        assert_eq!(ui.tree.focused(), Some(opener));
    }
}

#[test]
fn clicking_open_combobox_search_keeps_focus_and_filters() {
    for skin in SKINS {
        for id in [PointerId::Mouse, PointerId::Touch(1), PointerId::Pen(1)] {
            let mut ui = Harness::skin(skin, "combobox", "");
            let input = ui.node(skin.editor);
            ui.focus(skin.editor);
            assert!(ui.dispatch(InputEvent::TextCommit("C".into())).consumed);
            ui.layout();
            assert!(ui.collection(skin).open_state(&ui.tree).presented);
            assert!(ui.active(input).is_some());

            let bounds = ui.tree.visual_bounds(input).unwrap();
            let point = [bounds.x + 4.0, bounds.y + 4.0];
            let button = PointerButton::Primary;
            ui.dispatch(InputEvent::PointerDown { id, point, button });
            ui.dispatch(InputEvent::PointerUp { id, point, button });
            assert!(ui.collection(skin).open_state(&ui.tree).presented, "{id:?}");
            assert_eq!(ui.tree.focused(), Some(input), "{id:?}");
            assert!(ui.state(skin).accepted_value().as_str().is_none());

            assert!(ui.tree.set_text_selection_utf16(input, [0, 1]));
            assert!(ui.dispatch(InputEvent::TextCommit("Cyp".into())).consumed);
            assert_eq!(ui.collection(skin).filter_query(), "Cyp");
            assert_eq!(ui.active(input), Some(ui.node(skin.rows[3])));
        }
    }
}

#[test]
fn editable_collections_keep_physical_focus_and_only_autocomplete_commits_free_text() {
    for skin in SKINS {
        for kind in ["combobox", "autocomplete"] {
            let mut ui = Harness::skin(skin, kind, "");
            let input = ui.node(skin.editor);
            let [_, _, cedar, cypress] = skin.rows.map(|key| ui.node(key));
            ui.focus(skin.editor);
            ui.dispatch(InputEvent::TextCommit("C".into()));
            ui.layout();
            assert_eq!(ui.collection(skin).filter_query(), "C");
            assert_eq!(ui.active(input), Some(cedar));
            ui.key(KeyCode::Arrow(NavDirection::Down));
            assert_eq!(ui.active(input), Some(cypress));
            assert_eq!(ui.tree.focused(), Some(input));
            let selection = ui.tree.selected_range_utf16(input);
            assert!(ui.pointer(cedar, true).consumed);
            assert_eq!(ui.tree.focused(), Some(input));
            assert_eq!(ui.tree.selected_range_utf16(input), selection);
            assert!(ui.pointer(cedar, false).consumed);
            assert_eq!(ui.state(skin).accepted_value().as_str(), Some("cedar"));
            assert!(!ui.collection(skin).open_state(&ui.tree).presented);
            let platform = ui.tree.shortcut_platform();
            ui.stroke(KeyCode::Character("a".into()), platform.primary_modifiers());
            ui.dispatch(InputEvent::TextCommit("new entry".into()));
            ui.key(KeyCode::Enter);
            assert_eq!(ui.tree.focused(), Some(input));
            if kind == "autocomplete" {
                assert_eq!(ui.state(skin).accepted_value().as_str(), Some("new entry"));
            } else {
                assert_eq!(ui.state(skin).accepted_value().as_str(), Some("cedar"));
                assert_eq!(ui.collection(skin).filter_query(), "new entry");
                assert_eq!(ui.active(input), None);
                assert!(ui.collection(skin).open_state(&ui.tree).presented);
                ui.key(KeyCode::Escape);
                let attempt = ui.tree.drain_dismiss_attempts().next().unwrap();
                assert!(ui.runtime.resolve_collection_dismissal(
                    &mut ui.tree,
                    &ui.store,
                    attempt,
                    false,
                ));
                assert_eq!(ui.collection(skin).inline_input_value(), "new entry");
                assert_eq!(ui.collection(skin).filter_query(), "new entry");
                assert_eq!(ui.tree.focused(), Some(input));
            }
        }
    }
}

#[test]
fn autocomplete_arrow_accepts_the_only_match_before_form_submit() {
    for direction in [NavDirection::Up, NavDirection::Down] {
        let skin = SKINS[0];
        let source = skin.source("autocomplete", "");
        let source = source.replace(
            "template Beacon",
            "action submit() = \"save\"\ntemplate Beacon",
        );
        let mut source = source.replacen("    box {", "    form { on submit => emit submit()", 1);
        let collection = source.find("autocomplete &dial {").unwrap();
        source.insert_str(collection, "field { box @part(input) {");
        let form_end = source.rfind("    }\n}").unwrap();
        source.insert_str(form_end, "        } }\n");
        let mut ui = Harness::new(&source, skin.template);
        let input = ui.node(skin.editor);
        ui.focus(skin.editor);
        ui.dispatch(InputEvent::TextCommit("Cyp".into()));
        assert_eq!(ui.active(input), Some(ui.node(skin.rows[3])));
        ui.key(KeyCode::Arrow(direction));
        ui.key(KeyCode::Enter);
        assert_eq!(ui.state(skin).accepted_value().as_str(), Some("cypress"));
        assert_eq!(ui.collection(skin).inline_input_value(), "Cypress");
        assert!(ui.tree.pending_actions().is_empty());
    }
}

#[test]
fn palette_uses_opening_context_shortcuts_stable_matches_and_ime() {
    const LOCKED: ActionId = ActionId(11);
    const RUN: ActionId = ActionId(12);
    const HIDDEN: ActionId = ActionId(13);
    for skin in SKINS {
        let mut ui = Harness::skin(skin, "command_palette", "");
        let root = ui.mount.root();
        let prior = ui.node(skin.prior);
        let input = ui.node(skin.editor);
        let [disabled, enabled, ..] = skin.rows.map(|key| ui.node(key));
        ui.focus(skin.prior);
        ui.tree.set_command_entity(prior, Some(UiValue::I64(73)));
        ui.tree.commands_mut().register(
            CommandDescriptor::new(RUN, "Open 🧑‍🚀 log")
                .with_enablement(|_, context, _| context.entity() == Some(&UiValue::I64(73))),
        );
        ui.tree.commands_mut().register(
            CommandDescriptor::new(LOCKED, "Open 🧑‍🚀 log").with_availability(|_, _, _| {
                CommandAvailability::Disabled {
                    reason: Some("Read-only workspace".into()),
                }
            }),
        );
        ui.tree.commands_mut().register(
            CommandDescriptor::new(HIDDEN, "Open 🧑‍🚀 log")
                .with_availability(|_, _, _| CommandAvailability::Hidden),
        );
        let chord = |function| {
            KeyChord::single(KeyStroke::logical(
                KeyCode::Function(function),
                Default::default(),
            ))
        };
        assert!(
            ui.tree
                .install_keymap(root, vec![KeyBinding::new(chord(2), RUN)])
        );
        assert!(ui.tree.commands_mut().remap(RUN, Some(chord(4))));
        let id = ui.control(skin.control);
        assert!(
            ui.runtime
                .open_collection(&mut ui.tree, root, id, SeatId::PRIMARY)
        );
        ui.layout();
        assert_eq!(ui.tree.focused(), Some(input));
        assert_eq!(ui.active(input), Some(enabled));
        let row = ui.tree.semantic_node(disabled).unwrap();
        assert_eq!(row.description.as_deref(), Some("Read-only workspace"));
        assert!(row.flags.contains(SemanticsFlags::DISABLED));
        assert_eq!(ui.tree.state_attr(enabled, "data-shortcut"), Some("F4"));
        ui.key(KeyCode::Arrow(NavDirection::Up));
        assert_eq!(ui.active(input), Some(enabled));
        ui.key(KeyCode::Home);
        assert_eq!(ui.active(input), Some(enabled));
        assert_eq!(ui.tree.state_attr(enabled, "data-selected"), Some("true"));
        assert!(ui.collection(skin).open_state(&ui.tree).presented);
        ui.key(KeyCode::Arrow(NavDirection::Down));
        ui.dispatch(InputEvent::ImePreedit {
            text: "🧑‍🚀".into(),
            selection_utf16: None,
        });
        assert!(ui.tree.marked_range_utf16(input).is_some());
        assert_eq!(ui.collection(skin).inline_input_value(), "🧑‍🚀");
        assert_eq!(ui.collection(skin).filter_query(), "");
        ui.key(KeyCode::Enter);
        assert!(ui.tree.pending_actions().is_empty());
        ui.dispatch(InputEvent::TextCommit("🧑‍🚀".into()));
        assert_eq!(ui.collection(skin).filter_query(), "🧑‍🚀");
        let results = ui.collection(skin).command_results();
        assert_eq!(
            results.iter().map(|entry| entry.action).collect::<Vec<_>>(),
            [LOCKED, RUN]
        );
        assert_eq!(results[0].matched, results[1].matched);
        assert_eq!(results[1].matched.grapheme_ranges.len(), 1);
        assert_eq!(results[1].matched.grapheme_ranges.first(), Some(&(5..6)));
        assert_eq!(
            ui.tree.state_attr(enabled, "data-match-graphemes"),
            Some("5:6")
        );
        ui.stroke(
            KeyCode::Enter,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert!(ui.tree.pending_actions().is_empty());
        assert!(ui.collection(skin).open_state(&ui.tree).presented);
        ui.key(KeyCode::Enter);
        assert!(
            matches!(ui.tree.drain_actions().next(), Some(UiAction::Trigger {
            action: RUN, source, source_kind: ChangeSource::Keyboard, command_context: Some(context), ..
        }) if source == prior && context.entity() == Some(&UiValue::I64(73)))
        );
        assert_eq!(ui.tree.focused(), Some(prior));
        assert!(!ui.collection(skin).open_state(&ui.tree).presented);
    }
}

#[test]
fn palette_close_freezes_rendered_query_and_results_until_reopen() {
    const RUN: ActionId = ActionId(12);
    const OTHER: ActionId = ActionId(13);
    for skin in SKINS {
        for key in [Some(KeyCode::Enter), Some(KeyCode::Escape), None] {
            let mut ui = Harness::skin(skin, "command_palette", "");
            let root = ui.mount.root();
            let popup = ui.node(skin.content);
            let input = ui.node(skin.editor);
            let [row, second_row, ..] = skin.rows.map(|name| ui.node(name));
            ui.focus(skin.prior);
            ui.tree.set_exit_transition(popup, true);
            ui.tree
                .commands_mut()
                .register(CommandDescriptor::new(RUN, "Launch console"));
            ui.tree
                .commands_mut()
                .register(CommandDescriptor::new(OTHER, "Quit"));
            let id = ui.control(skin.control);
            assert!(
                ui.runtime
                    .open_collection(&mut ui.tree, root, id, SeatId::PRIMARY)
            );
            ui.dispatch(InputEvent::TextCommit("Launch".into()));
            ui.layout();
            let row_bounds = ui.tree.visual_bounds(row).unwrap();
            assert!(!ui.tree.eligibility(second_row).is_painted());

            if let Some(key) = key {
                ui.key(key);
            } else {
                assert!(ui.pointer(ui.node(skin.prior), true).consumed);
                assert!(ui.pointer(ui.node(skin.prior), false).consumed);
            }
            let attempt = ui.tree.drain_dismiss_attempts().next();
            if let Some(attempt) = attempt {
                assert!(ui.runtime.resolve_collection_dismissal(
                    &mut ui.tree,
                    &ui.store,
                    attempt,
                    true,
                ));
            }
            ui.layout();
            assert!(!ui.collection(skin).open_state(&ui.tree).presented);
            assert!(
                ui.tree
                    .pseudo_state(popup)
                    .contains(fret_core::PseudoState::EXITING)
            );
            assert_eq!(ui.collection(skin).filter_query(), "Launch");
            assert_eq!(ui.collection(skin).command_results().len(), 1);
            assert_eq!(ui.tree.visual_bounds(row), Some(row_bounds));
            assert!(ui.tree.eligibility(row).is_painted());
            assert!(!ui.tree.can_interact_in(root, row, Interaction::Read));
            assert!(!ui.tree.eligibility(second_row).is_painted());
            assert!(
                matches!(ui.tree.kind(input), Some(fret_core::NodeKind::Text(query)) if query == "Launch")
            );
            assert_eq!(
                ui.tree.state_attr(row, "data-label"),
                Some("Launch console")
            );

            assert!(
                ui.runtime
                    .open_collection(&mut ui.tree, root, id, SeatId::PRIMARY)
            );
            ui.layout();
            assert!(
                matches!(ui.tree.kind(input), Some(fret_core::NodeKind::Text(query)) if query.is_empty())
            );
            assert_eq!(ui.collection(skin).command_results().len(), 2);
            assert!(ui.tree.eligibility(second_row).is_painted());
        }
    }
}

#[test]
fn missing_content_is_reported_for_the_authored_skin() {
    for skin in SKINS {
        let source = skin.source("select", "").replace(" @part(content)", "");
        let mut runtime = BaseRuntime::default();
        let error = runtime
            .mount(
                &mut UiTree::new(),
                &mut DataStore::new(),
                parse_blueprint(&source).unwrap(),
                skin.template,
                Default::default(),
            )
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("select") && error.contains("content"),
            "{error}"
        );
    }
}

#[test]
fn fuzzy_matches_keep_utf8_and_extended_graphemes_aligned() {
    let text = "A e\u{301} 🧑‍🚀!";
    let matched = fuzzy_match(text, "E\u{301}🧑‍🚀!").unwrap();
    assert_eq!(matched.grapheme_ranges, [2..3, 4..6]);
    assert_eq!(
        matched
            .byte_ranges
            .iter()
            .map(|range| &text[range.clone()])
            .collect::<Vec<_>>(),
        ["e\u{301}", "🧑‍🚀!"]
    );
    assert!(fuzzy_match(text, "e").is_none());
    assert!(fuzzy_match(text, "🚀").is_none());
    assert!(fuzzy_match(text, "!").unwrap().score < fuzzy_match("!", "!").unwrap().score);
    assert!(fuzzy_match(text, "").unwrap().grapheme_ranges.is_empty());
}

#[test]
fn virtual_listbox_reuses_mounts_and_retires_stale_actions_across_ten_thousand_rows() {
    const ROWS: usize = 10_000;
    const SLOTS: usize = 32;
    let mut ui = Harness::new(
        r#"@fret(1)
template Spool { listbox &spool { key: "spool"; box @part(content) } }"#,
        "Spool",
    );
    let module = parse_blueprint(
        r#"
        @fret(1)

        template Spindle {
            state title: String = ""
            text {
                value: title
                height: 20px
                flex-shrink: 0
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(module, "Spindle", SLOTS, ["title"]);
    let keys: Vec<SmolStr> = (0..ROWS)
        .map(|index| format!("row-{index}").into())
        .collect();
    let data: Vec<_> = (0..ROWS)
        .map(|index| [UiValue::from(format!("Row {index}").as_str())])
        .collect();
    let owner = ui.node("spool");
    let id = ui.control("spool");
    let items = keys
        .iter()
        .cloned()
        .zip(&data)
        .map(|(key, values)| CollectionItem::new(key, values[0].as_str().unwrap()))
        .collect();
    assert!(ui.runtime.set_collection_items(&mut ui.tree, id, items));
    ui.focus("spool");
    let window = |ui: &mut Harness, pool: &mut VirtualRowPool<SmolStr>, offset: usize| {
        assert!(
            ui.runtime
                .reconcile_collection_window(
                    &mut ui.tree,
                    &mut ui.store,
                    id,
                    pool,
                    (offset..offset + SLOTS).map(|index| (index, &data[index][..])),
                )
                .unwrap()
        );
    };
    window(&mut ui, &mut pool, 0);
    let warmed = ui.tree.len();
    let retained: Vec<_> = keys[..SLOTS]
        .iter()
        .map(|key| {
            let mount = pool.row_mount(key).unwrap();
            (
                mount.root_instance(),
                mount.root(),
                pool.row_path(key, "title").unwrap(),
            )
        })
        .collect();
    let (_, first, path) = retained[0];
    let mut removals = ui.tree.removal_cursor();
    let token = pool.slot_token(&keys[0]).unwrap();
    let stale = SemanticActionRequest::new(&ui.tree, first, SemanticsActions::ACTIVATE, None);
    assert_eq!(ui.active(owner), Some(first));
    assert_eq!(
        ui.tree.semantic_node(first).unwrap().size_of_set,
        Some(ROWS)
    );
    window(&mut ui, &mut pool, 1);
    assert_eq!(ui.active(owner), None);
    assert!(!pool.accepts_slot_token(token));
    assert!(!pool.set_guarded(&ui.tree, &mut ui.store, token, path, "stale".into()));
    assert!(
        ui.runtime
            .dispatch_semantic(
                &mut ui.tree,
                &mut ui.store,
                ui.mount.root(),
                SeatId::PRIMARY,
                stale
            )
            .is_none()
    );
    assert!(ui.tree.node_for_semantics_id(stale.semantics_id).is_none());
    for offset in 2..=ROWS - SLOTS {
        window(&mut ui, &mut pool, offset);
        assert_eq!(pool.resident_slots(), SLOTS);
        assert_eq!(ui.tree.len(), warmed);
        let index = offset + SLOTS - 1;
        let (instance, node, path) = retained[index % SLOTS];
        let mount = pool.row_mount(&keys[index]).unwrap();
        assert_eq!((mount.root_instance(), mount.root()), (instance, node));
        assert_eq!(pool.row_path(&keys[index], "title"), Some(path));
        assert_eq!(ui.store.get(path), Some(&data[index][0]));
    }
    assert_eq!(ui.tree.drain_removals(&mut removals).unwrap().count(), 0);
    let last = pool.row_mount(&keys[ROWS - 1]).unwrap().root();
    assert_eq!(
        ui.tree.semantic_node(last).unwrap().position_in_set,
        Some(ROWS)
    );
    let request = SemanticActionRequest::new(&ui.tree, last, SemanticsActions::ACTIVATE, None);
    assert!(
        ui.runtime
            .dispatch_semantic(
                &mut ui.tree,
                &mut ui.store,
                ui.mount.root(),
                SeatId::PRIMARY,
                request
            )
            .is_some()
    );
    assert_eq!(
        ui.runtime.state(id).unwrap().accepted_value().as_str(),
        Some(keys[ROWS - 1].as_str())
    );
}
