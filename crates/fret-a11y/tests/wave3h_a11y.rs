use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::accesskit::{
    Action, ActionData, ActionRequest, NodeId as AccessId, Role, TreeId, TreeUpdate,
};
use fret_a11y::{Accessibility, ActionResult, GraftTarget};
use fret_base::{BaseRuntime, WriteIssue};
use fret_core::{
    ActionId, ChangeSource, FocusMode, NodeId, NodeKind, NodeStyle, PseudoState, SeatId, UiTree,
    Utf16Range,
    behaviors::{Layer, LayerKind},
    layout::{LayoutPass, Length, ViewportMetrics},
    semantics::{A11yChange, SemanticsFlags, SemanticsNode, SemanticsNumeric, SemanticsRole},
    text::{TextEditConfig, TextLayoutCache},
};
use fret_data::{DataStore, UiValue, parse_blueprint};
use fret_render::Rect;

const TARGET: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

struct Editor {
    tree: UiTree,
    root: NodeId,
    id: NodeId,
    text: TextLayoutCache,
    bridge: Accessibility,
}

impl Editor {
    fn new(value: &str, multiline: bool) -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let id = tree
            .spawn_child(
                root,
                NodeKind::Text(value.into()),
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(220.0);
                    style.height = Length::Px(96.0);
                    style.focus_mode = FocusMode::All;
                }),
            )
            .unwrap();
        tree.set_text_input(
            id,
            Some(TextEditConfig::default().with(|config| config.multiline = multiline)),
        );
        let mut text = TextLayoutCache::new();
        assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        Self {
            tree,
            root,
            id,
            text,
            bridge,
        }
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([240.0, 120.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn publish(&mut self) -> TreeUpdate {
        let mut updates = Vec::new();
        self.bridge
            .update_if_active(&self.tree, self.root, &mut self.text, TARGET, |produce| {
                updates.push(produce())
            });
        let [update]: [_; 1] = updates.try_into().unwrap();
        update
    }

    fn update(&mut self, consumer: &mut Tree) {
        consumer.update_and_process_changes(self.publish(), &mut IgnoreChanges);
    }

    fn node<'a>(&self, consumer: &'a Tree) -> NodeRef<'a> {
        lookup(consumer, self.bridge.published_id(self.id).unwrap()).unwrap()
    }

    fn act(&mut self, request: ActionRequest) -> ActionResult {
        self.bridge.action(&mut self.tree, request)
    }

    fn reject(&mut self, request: ActionRequest) {
        let edit = self.tree.text_edit(self.id).unwrap();
        let before = (
            edit.doc_revision(),
            edit.visual_selection(),
            self.tree.focused(),
        );
        let action = request.action;
        assert_eq!(self.act(request), ActionResult::Ignored, "{action:?}");
        let edit = self.tree.text_edit(self.id).unwrap();
        assert_eq!(
            (
                edit.doc_revision(),
                edit.visual_selection(),
                self.tree.focused()
            ),
            before
        );
        assert!(self.tree.pending_actions().is_empty());
    }
}

fn lookup(consumer: &Tree, id: AccessId) -> Option<NodeRef<'_>> {
    consumer.state().node_by_tree_local_id(id, TreeId::ROOT)
}

fn request(node: NodeRef<'_>, action: Action, data: Option<ActionData>) -> ActionRequest {
    let (target_node, target_tree) = node.locate();
    ActionRequest {
        action,
        data,
        target_node,
        target_tree,
    }
}

fn text_request(node: NodeRef<'_>, action: Action, value: &str) -> ActionRequest {
    request(node, action, Some(ActionData::Value(value.into())))
}

fn select_all(node: NodeRef<'_>) -> ActionRequest {
    assert!(node.data().supports_action(Action::SetTextSelection));
    request(
        node,
        Action::SetTextSelection,
        Some(ActionData::SetTextSelection(
            node.document_range().to_text_selection(),
        )),
    )
}

#[test]
fn selection_rejects_old_run_positions_before_and_after_cursor_republication() {
    let mut editor = Editor::new("a😀e\u{301}z", false);
    editor.layout();
    let mut consumer = Tree::new(editor.publish(), true);
    let node = editor.node(&consumer);
    let shell = node.locate().0;
    let runs = node.data().children().to_vec();
    let old = select_all(node);
    let old_replace = text_request(node, Action::ReplaceSelectedText, "stale");
    let edit = editor.tree.text_edit(editor.id).unwrap();
    let epoch = edit.text_run_epoch();
    let revision = edit.doc_revision();

    assert!(editor.tree.set_text_selection_utf16(editor.id, [1, 1]));
    let edit = editor.tree.text_edit(editor.id).unwrap();
    assert_ne!(edit.doc_revision(), revision);
    assert_eq!(edit.text_run_epoch(), epoch);
    editor.reject(old.clone());
    editor.reject(old_replace.clone());

    editor.update(&mut consumer);
    editor.reject(old);
    editor.reject(old_replace);
    assert!(lookup(&consumer, shell).is_none());
    let node = editor.node(&consumer);
    assert!(runs.iter().all(|&id| lookup(&consumer, id).is_none()));
    assert_eq!(editor.act(select_all(node)), ActionResult::Handled);
    assert_eq!(
        editor.tree.selected_range_utf16(editor.id),
        Some(Utf16Range::new(0, 6))
    );
}

#[test]
fn selection_rejects_old_runs_after_edit_and_byte_identical_external_sync() {
    let mut editor = Editor::new("first", false);
    editor.layout();
    let mut consumer = Tree::new(editor.publish(), true);
    let value = "other";
    for sync in [false, true] {
        let node = editor.node(&consumer);
        let stale = select_all(node);
        let runs = node.data().children().to_vec();
        let edit = editor.tree.text_edit(editor.id).unwrap();
        let before = (
            edit.doc_revision(),
            edit.text_run_epoch(),
            edit.content_revision(),
        );
        if sync {
            editor
                .tree
                .set_text_authoritative(editor.id, value)
                .unwrap();
        } else {
            let set = text_request(node, Action::SetValue, value);
            assert_eq!(editor.act(set), ActionResult::TextEdited(editor.id));
        }
        let edit = editor.tree.text_edit(editor.id).unwrap();
        assert_ne!(edit.doc_revision(), before.0);
        assert_ne!(edit.text_run_epoch(), before.1);
        assert_eq!(edit.content_revision(), before.2 + u64::from(!sync));
        editor.reject(stale.clone());

        editor.layout();
        editor.update(&mut consumer);
        assert!(runs.iter().all(|&id| lookup(&consumer, id).is_none()));
        editor.reject(stale);
        assert_eq!(editor.node(&consumer).document_range().text(), value);
    }
}

#[test]
fn reflow_retires_run_positions_without_changing_document_revision() {
    let mut editor = Editor::new("wrap around a narrow field", true);
    editor.layout();
    let mut consumer = Tree::new(editor.publish(), true);
    let node = editor.node(&consumer);
    let old_shell = node.locate().0;
    let &[old_run] = node.data().children() else {
        panic!("expected one wide line")
    };
    let stale = select_all(node);
    let stale_set = text_request(node, Action::SetValue, "stale");
    let edit = editor.tree.text_edit(editor.id).unwrap();
    let before = (edit.doc_revision(), edit.text_run_epoch());

    editor
        .tree
        .node_mut(editor.id)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(65.0))
        .unwrap();
    editor.layout();
    let edit = editor.tree.text_edit(editor.id).unwrap();
    assert_eq!(edit.doc_revision(), before.0);
    assert_ne!(edit.text_run_epoch(), before.1);
    editor.reject(stale.clone());
    editor.reject(stale_set.clone());

    editor.update(&mut consumer);
    assert!(lookup(&consumer, old_run).is_none());
    assert!(lookup(&consumer, old_shell).is_none());
    let node = editor.node(&consumer);
    assert!(node.data().children().len() > 1);
    editor.reject(stale);
    editor.reject(stale_set);
    assert_eq!(editor.act(select_all(node)), ActionResult::Handled);
}

#[test]
fn caller_managed_reflow_revokes_old_text_actions_before_publication() {
    let mut editor = Editor::new("wrap around a narrow field", true);
    editor.layout();
    let mut consumer = Tree::new(editor.publish(), true);
    let node = editor.node(&consumer);
    let old_shell = node.locate().0;
    let &[old_run] = node.data().children() else {
        panic!("expected one wide line");
    };
    let stale = select_all(node);
    let stale_set = text_request(node, Action::SetValue, "stale");
    let epoch = editor.tree.text_edit(editor.id).unwrap().text_run_epoch();
    editor
        .tree
        .node_mut(editor.id)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 65.0, 96.0))
        .unwrap();
    assert_eq!(
        editor.tree.text_edit(editor.id).unwrap().text_run_epoch(),
        epoch
    );
    editor.reject(stale.clone());
    editor.reject(stale_set.clone());

    editor.update(&mut consumer);
    assert!(lookup(&consumer, old_run).is_none());
    assert!(lookup(&consumer, old_shell).is_none());
    let node = editor.node(&consumer);
    assert!(node.data().children().len() > 1);
    editor.reject(stale);
    editor.reject(stale_set);
    assert_eq!(editor.act(select_all(node)), ActionResult::Handled);
}

#[test]
fn installed_geometry_refresh_journals_only_the_affected_editor() {
    let mut editor = Editor::new("same text and bounds", false);
    let siblings: Vec<_> = (0..128)
        .map(|_| {
            let id = editor
                .tree
                .spawn_child(
                    editor.root,
                    NodeKind::Text("unchanged editor".into()),
                    NodeStyle::default(),
                )
                .unwrap();
            editor.tree.set_text_input(id, Some(Default::default()));
            id
        })
        .collect();
    let mut consumer = Tree::new(editor.publish(), true);
    let siblings: Vec<_> = siblings
        .into_iter()
        .map(|id| editor.bridge.published_id(id).unwrap())
        .collect();
    for &id in &siblings {
        assert!(lookup(&consumer, id).unwrap().supports_text_ranges());
    }
    let node = editor.node(&consumer);
    let runs = node.data().children().to_vec();
    let stale = select_all(node);
    let epoch = editor.tree.text_edit(editor.id).unwrap().text_run_epoch();
    let mut cursor = editor.tree.subscribe_a11y();
    editor.tree.clear_dirty();

    editor
        .text
        .refresh_editor(&mut editor.tree, editor.root, editor.id)
        .unwrap();
    assert_ne!(
        editor.tree.text_edit(editor.id).unwrap().text_run_epoch(),
        epoch
    );
    editor.reject(stale.clone());

    assert_eq!(
        cursor.pull(&editor.tree).unwrap().collect::<Vec<_>>(),
        [(editor.id, A11yChange::Full)]
    );
    let delta = editor.publish();
    assert!(delta.tree.is_none());
    let current = editor.bridge.published_id(editor.id).unwrap();
    let parent = editor.bridge.published_id(editor.root).unwrap();
    let contents = lookup(&consumer, parent).unwrap().data().children()[0];
    assert_eq!(delta.nodes.len(), 4);
    assert!(delta.nodes.iter().any(|(id, _)| *id == current));
    assert!(delta.nodes.iter().all(|(id, node)| {
        [current, parent, contents].contains(id) || node.role() == Role::TextRun
    }));
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    assert!(siblings.iter().all(|&id| lookup(&consumer, id).is_some()));
    assert!(runs.iter().all(|&id| lookup(&consumer, id).is_none()));
    editor.reject(stale);
    editor
        .text
        .refresh_editor(&mut editor.tree, editor.root, editor.id)
        .unwrap();
    assert!(!cursor.has_pending(&editor.tree));
    editor
        .bridge
        .update_if_active(&editor.tree, editor.root, &mut editor.text, TARGET, |_| {
            panic!("unchanged geometry must not request a publication")
        });
    assert_eq!(
        editor.act(select_all(editor.node(&consumer))),
        ActionResult::Handled
    );
}

#[test]
fn recycling_a_b_a_retires_actions_and_run_ids_from_both_prior_occupants() {
    let mut editor = Editor::new("item A", false);
    editor
        .tree
        .node_mut(editor.id)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::TextInput)))
        .unwrap();
    editor.tree.set_click_action(editor.id, Some(ActionId(5)));
    let mut consumer = Tree::new(editor.publish(), true);
    let mut retired = Vec::new();
    let mut retired_runs = Vec::new();
    for value in ["item B", "item A"] {
        let node = editor.node(&consumer);
        retired_runs.extend_from_slice(node.data().children());
        let requests = [
            request(node, Action::Click, None),
            request(node, Action::Focus, None),
            text_request(node, Action::SetValue, "stale"),
            select_all(node),
            text_request(node, Action::ReplaceSelectedText, "stale"),
        ];
        assert!(
            requests
                .iter()
                .all(|r| node.data().supports_action(r.action))
        );
        retired.extend(requests);

        let previous = editor.tree.occupant_id(editor.id).unwrap();
        let next = editor.tree.retire_occupant(editor.id).unwrap();
        assert_ne!(next, previous.epoch);
        assert!(!previous.is_live_in(&editor.tree));
        for request in &retired {
            editor.reject(request.clone());
        }
        editor
            .tree
            .set_text_authoritative(editor.id, value)
            .unwrap();

        editor.update(&mut consumer);
        assert!(
            retired_runs
                .iter()
                .all(|&id| lookup(&consumer, id).is_none())
        );
        let current = editor.node(&consumer);
        assert_eq!(current.document_range().text(), value);
        for request in &retired {
            assert!(lookup(&consumer, request.target_node).is_none());
            editor.reject(request.clone());
            if request.action == Action::SetTextSelection {
                editor.reject(ActionRequest {
                    target_node: current.locate().0,
                    ..request.clone()
                });
            }
        }
    }
    assert_eq!(
        editor.act(select_all(editor.node(&consumer))),
        ActionResult::Handled
    );
}

#[test]
fn native_set_value_validates_the_logarithmic_number_domain() {
    let source = r#"
        @fret(1)
        template Main {
            drag_number &number {
                key: "number"
                default-value: 20.0
                log-scale: true
                min: 1
                max: 100
                text_input @part(input) { key: "editor"; width: 100px; height: 24px; }
            }
        }
    "#;
    let mut base = BaseRuntime::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let editor = tree.find_by_key(root, "editor").unwrap();
    let control = base
        .control(tree.find_by_key(root, "number").unwrap())
        .unwrap();
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])).with_text(&mut text, 1.0));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [update]: [_; 1] = bridge
        .update(&tree, root, &mut text, TARGET)
        .try_into()
        .unwrap();
    let mut consumer = Tree::new(update, true);
    let node = lookup(&consumer, bridge.published_id(editor).unwrap()).unwrap();
    assert_eq!(node.role(), Role::SpinButton);
    assert!(node.data().supports_action(Action::SetValue));

    let mut set_value = |consumer: &mut Tree, data| {
        let node = lookup(consumer, bridge.published_id(editor).unwrap()).unwrap();
        let handled = match bridge.action(&mut tree, request(node, Action::SetValue, Some(data))) {
            ActionResult::Widget(request) => base
                .dispatch_semantic(&mut tree, &mut store, root, SeatId::PRIMARY, request)
                .is_some(),
            ActionResult::TextEdited(target) => {
                assert_eq!(target, editor);
                base.notify_text_edited(
                    &mut tree,
                    &mut store,
                    root,
                    target,
                    ChangeSource::Programmatic,
                );
                !matches!(
                    base.state(control).unwrap().issue(),
                    Some(WriteIssue::Rejected(rejection)) if rejection.code == "invalid-number"
                )
            }
            ActionResult::Ignored => false,
            result => panic!("unexpected native action result: {result:?}"),
        };
        for update in bridge.update(&tree, root, &mut text, TARGET) {
            consumer.update_and_process_changes(update, &mut IgnoreChanges);
        }
        (
            handled,
            base.state(control).unwrap().accepted_value().clone(),
        )
    };

    for value in [0.0, -5.0, 0.5, 101.0, f64::NAN] {
        assert_eq!(
            set_value(&mut consumer, ActionData::NumericValue(value)),
            (false, UiValue::F64(20.0))
        );
    }
    for value in ["0", "-5", "0.5", "101"] {
        assert_eq!(
            set_value(&mut consumer, ActionData::Value(value.into())),
            (false, UiValue::F64(20.0))
        );
    }
    assert_eq!(
        set_value(&mut consumer, ActionData::NumericValue(50.0)),
        (true, UiValue::F64(50.0))
    );
    assert_eq!(
        set_value(&mut consumer, ActionData::Value("100".into())),
        (true, UiValue::F64(100.0))
    );
}

#[test]
fn password_projection_is_identical_across_secret_values_and_rejects_edits() {
    let mut editor = Editor::new("was public", false);
    editor.layout();
    let mut consumer = Tree::new(editor.publish(), true);
    let stale = select_all(editor.node(&consumer));
    editor
        .tree
        .node_mut(editor.id)
        .unwrap()
        .set_semantics(Some(SemanticsNode::default().with(|node| {
            node.flags = SemanticsFlags::SECRET;
            node.numeric = Some(SemanticsNumeric {
                value: 9.0,
                min: 0.0,
                max: 10.0,
                step: 1.0,
            });
        })))
        .unwrap();
    editor.reject(stale.clone());

    let mut baseline = None;
    let mut masked_id = None;
    for value in ["", "a", "super-secret-password-12345", "e\u{301}👩‍🚀"] {
        editor
            .tree
            .set_text_authoritative(editor.id, value)
            .unwrap();
        let end = value.encode_utf16().count();
        assert!(editor.tree.set_text_selection_utf16(editor.id, [0, end]));
        editor.layout();
        editor.update(&mut consumer);
        let node = editor.node(&consumer);
        assert_eq!(*masked_id.get_or_insert(node.locate().0), node.locate().0);
        assert_eq!(node.role(), Role::PasswordInput);
        assert_eq!(node.raw_value(), None);
        assert_eq!(node.data().numeric_value(), None);
        assert!(node.data().children().is_empty() && node.data().character_lengths().is_empty());
        assert!(!node.supports_text_ranges() && !node.has_text_selection());
        for action in [
            text_request(node, Action::SetValue, "attempt"),
            request(node, Action::SetValue, Some(ActionData::NumericValue(7.0))),
            text_request(node, Action::ReplaceSelectedText, "attempt"),
            stale.clone(),
        ] {
            assert!(!node.data().supports_action(action.action));
            editor.reject(action);
        }
        assert_eq!(editor.tree.text_edit(editor.id).unwrap().draft(), value);

        let expected = baseline.get_or_insert_with(|| node.data().clone());
        assert_eq!(node.data(), expected);
        assert_eq!(format!("{:?}", node.data()), format!("{expected:?}"));
    }
}

#[test]
fn public_single_and_multiline_editors_accept_consumer_text_actions() {
    for (multiline, role, replacement, expected) in [
        (false, Role::TextInput, "e\u{301}", "ae\u{301}z"),
        (true, Role::MultilineTextInput, "e\u{301}\n", "ae\u{301}\nz"),
    ] {
        let mut editor = Editor::new("initial", multiline);
        editor.layout();
        let mut consumer = Tree::new(editor.publish(), true);
        let node = editor.node(&consumer);
        assert_eq!(node.role(), role);
        assert!(node.data().supports_action(Action::SetValue));
        let set = text_request(node, Action::SetValue, "a😀z");
        assert_eq!(editor.act(set), ActionResult::TextEdited(editor.id));
        editor.update(&mut consumer);

        let node = editor.node(&consumer);
        assert_eq!(node.document_range().text(), "a😀z");
        assert!(node.data().supports_action(Action::SetTextSelection));
        let mut range = node.document_range();
        let anchor = node.document_start().forward_to_character_start();
        range.set_start(anchor);
        range.set_end(anchor.forward_to_character_start());
        let selection = request(
            node,
            Action::SetTextSelection,
            Some(ActionData::SetTextSelection(range.to_text_selection())),
        );
        assert_eq!(editor.act(selection), ActionResult::Handled);
        assert_eq!(
            editor.tree.selected_range_utf16(editor.id),
            Some(Utf16Range::new(1, 3))
        );
        editor.update(&mut consumer);

        let node = editor.node(&consumer);
        assert_eq!(node.text_selection().unwrap().text(), "😀");
        assert!(node.data().supports_action(Action::ReplaceSelectedText));
        let replace = text_request(node, Action::ReplaceSelectedText, replacement);
        assert_eq!(editor.act(replace), ActionResult::TextEdited(editor.id));
        editor.update(&mut consumer);
        assert_eq!(editor.node(&consumer).document_range().text(), expected);
    }
}

#[test]
fn native_set_value_commits_an_equal_session_draft_and_leaves_an_idle_value_alone() {
    use fret_core::{CommitPolicy, EditPhase, InputEvent, PathId, UiAction, WriteBinding};

    let mut editor = Editor::new("before", false);
    editor.tree.set_write_bindings(
        editor.id,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit: CommitPolicy::Session,
            },
        )],
    );
    let mut consumer = Tree::new(editor.publish(), true);
    let revision = editor.tree.text_edit(editor.id).unwrap().doc_revision();
    let idle = text_request(editor.node(&consumer), Action::SetValue, "before");
    assert_eq!(editor.act(idle), ActionResult::Handled);
    assert_eq!(
        editor.tree.text_edit(editor.id).unwrap().doc_revision(),
        revision
    );
    assert!(editor.tree.pending_actions().is_empty());

    assert!(editor.tree.set_focus_in(editor.root, editor.id));
    assert!(
        editor
            .tree
            .dispatch(
                editor.root,
                InputEvent::TextCommit(" draft".into()),
                Default::default()
            )
            .consumed
    );
    editor.update(&mut consumer);
    let unchanged_draft = text_request(editor.node(&consumer), Action::SetValue, "before draft");
    assert_eq!(
        editor.act(unchanged_draft),
        ActionResult::TextEdited(editor.id)
    );
    let [begin, live, commit]: [UiAction; 3] = editor
        .tree
        .drain_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let stage = |action| match action {
        UiAction::SetPath { tx, phase, .. } => (tx, phase),
        _ => panic!("expected text session action"),
    };
    let (tx, phase) = stage(begin);
    assert_eq!(phase, EditPhase::Begin);
    assert_eq!(stage(live), (tx, EditPhase::Live));
    assert_eq!(stage(commit), (tx, EditPhase::Commit));
}

#[test]
fn live_editor_eligibility_blocks_edits_before_the_consumer_updates() {
    #[derive(Debug, Clone, Copy)]
    enum Barrier {
        ReadOnly,
        Disabled,
        Hidden,
        Exiting,
        Modal,
    }

    for barrier in [
        Barrier::ReadOnly,
        Barrier::Disabled,
        Barrier::Hidden,
        Barrier::Exiting,
        Barrier::Modal,
    ] {
        let mut editor = Editor::new("keep", false);
        let consumer = Tree::new(editor.publish(), true);
        let node = editor.node(&consumer);
        let selection = select_all(node);
        let tree = &mut editor.tree;
        match barrier {
            Barrier::ReadOnly => tree.set_pseudo_state(editor.root, PseudoState::READ_ONLY, true),
            Barrier::Disabled => tree.set_pseudo_state(editor.root, PseudoState::DISABLED, true),
            Barrier::Exiting => tree.set_pseudo_state(editor.root, PseudoState::EXITING, true),
            Barrier::Hidden => {
                tree.node_mut(editor.id)
                    .unwrap()
                    .set_semantics(Some(
                        SemanticsNode::default().with(|node| node.flags = SemanticsFlags::HIDDEN),
                    ))
                    .unwrap();
            }
            Barrier::Modal => {
                let dialog = tree.spawn(NodeKind::Box, NodeStyle::default());
                tree.open_layer(editor.root, Layer::new(dialog, LayerKind::Modal))
                    .unwrap();
            }
        }
        for action in [Action::SetValue, Action::ReplaceSelectedText] {
            assert!(node.data().supports_action(action));
            editor.reject(text_request(node, action, "attempt"));
        }
        if matches!(barrier, Barrier::ReadOnly) {
            assert_eq!(editor.act(selection), ActionResult::Handled);
            assert_eq!(
                editor.tree.selected_range_utf16(editor.id),
                Some(Utf16Range::new(0, 4))
            );
        } else {
            editor.reject(selection);
        }
        assert_eq!(
            editor.tree.text_edit(editor.id).unwrap().draft(),
            "keep",
            "{barrier:?}"
        );
    }
}
