use fret_core::behaviors::{FocusCause, SelectionMode};
use fret_core::input::{KeyBinding, KeyChord, KeyCode, KeyStroke, Modifiers};
use fret_core::layout::{Display, FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
use fret_core::semantics::{SemanticsActions as A, SemanticsFlags as F, SemanticsRole};
use fret_core::{
    ActionId, ActiveInputDevice, InputEvent, InputResponse, NavDirection, NodeId, NodeKind,
    NodeStyle, PseudoState, SeatId, UiAction, UiTree,
};
use fret_widgets::primitives::{Primitive, TreeItem, TreeView, Widgets};

struct Ui {
    tree: UiTree,
    widgets: Widgets,
    root: NodeId,
}

impl Ui {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.flex_direction = FlexDirection::Column;
            }),
        );
        Self {
            tree,
            widgets: Widgets::default(),
            root,
        }
    }

    fn spawn(&mut self, primitive: Primitive, style: NodeStyle) -> NodeId {
        self.widgets
            .spawn(&mut self.tree, Some(self.root), primitive, style)
            .unwrap()
    }

    fn outline(&mut self, items: Vec<TreeItem>, selection: SelectionMode) -> NodeId {
        self.spawn(
            Primitive::TreeView(TreeView::new(items, selection)),
            NodeStyle::default(),
        )
    }

    fn row(&self, outline: NodeId, key: &str) -> NodeId {
        self.widgets.tree_row(outline, key).unwrap()
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch(&mut self.tree, self.root, event, Default::default())
    }

    fn key(&mut self, key: KeyCode, modifiers: Modifiers) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        })
    }

    fn focus_after(&mut self, key: KeyCode, modifiers: Modifiers, target: NodeId) {
        let response = self.key(key, modifiers);
        assert!(response.consumed);
        assert_eq!(self.tree.focused(), Some(target));
    }
}

fn item(key: &str, label: &str, children: Vec<TreeItem>) -> TreeItem {
    TreeItem {
        key: key.into(),
        label: label.into(),
        expanded: false,
        children,
    }
}

const PLAIN: Modifiers = Modifiers {
    shift: false,
    ctrl: false,
    alt: false,
    meta: false,
};
const SHIFT: Modifiers = Modifiers {
    shift: true,
    ..PLAIN
};

#[test]
fn five_hundred_rows_share_one_tab_stop_and_remember_the_active_row() {
    let mut ui = Ui::new();
    let button = |label: &str| Primitive::Button {
        label: label.into(),
        action: None,
    };
    let before = ui.spawn(button("Before"), NodeStyle::default());
    let outline = ui.outline(
        (0..500)
            .map(|i| {
                let label = format!("Row {i}");
                item(&label, &label, vec![])
            })
            .collect(),
        SelectionMode::Single,
    );
    let after = ui.spawn(button("After"), NodeStyle::default());
    let first = ui.row(outline, "Row 0");
    let last = ui.row(outline, "Row 499");
    let middle = ui.row(outline, "Row 250");

    ui.focus_after(KeyCode::Tab, PLAIN, before);
    ui.focus_after(KeyCode::Tab, PLAIN, first);
    ui.focus_after(KeyCode::End, PLAIN, last);
    assert_eq!(ui.tree.focus_cause(), FocusCause::Navigated);
    ui.focus_after(KeyCode::Tab, PLAIN, after);
    ui.focus_after(KeyCode::Tab, SHIFT, last);
    ui.focus_after(KeyCode::Tab, SHIFT, before);

    assert!(ui.tree.set_focus_in(ui.root, middle));
    ui.focus_after(KeyCode::Tab, PLAIN, after);
    ui.focus_after(KeyCode::Tab, SHIFT, middle);
    ui.focus_after(KeyCode::Tab, PLAIN, after);
    let group = ui.widgets.tree_row_parts(middle).unwrap().group;
    assert!(ui.tree.remove_subtree(group));
    ui.focus_after(KeyCode::Tab, SHIFT, first);
    ui.focus_after(KeyCode::Tab, SHIFT, before);
}

#[test]
fn arrows_and_asterisk_follow_the_visible_branch_hierarchy() {
    use KeyCode::Arrow;
    use NavDirection::{Down, Left, Right};

    let mut ui = Ui::new();
    let outline = ui.outline(
        vec![
            item(
                "a",
                "Alpha",
                vec![
                    item("a1", "Alpha one", vec![]),
                    item("a2", "Alpha two", vec![item("a21", "Alpha leaf", vec![])]),
                ],
            ),
            item("b", "Beta", vec![item("b1", "Beta one", vec![])]),
        ],
        SelectionMode::Single,
    );
    let [a, a1, a2, a21, b, b1] =
        ["a", "a1", "a2", "a21", "b", "b1"].map(|key| ui.row(outline, key));
    let parts = ui.widgets.tree_row_parts(a).unwrap();
    let expansion = |tree: &UiTree, row, action, open| {
        let semantics = tree.semantic_node(row).unwrap();
        assert_eq!(semantics.role, SemanticsRole::TreeItem);
        assert_eq!(semantics.flags.contains(F::EXPANDED), open);
        assert_eq!(semantics.actions & (A::EXPAND | A::COLLAPSE), action);
    };
    assert_eq!(
        ui.tree.semantic_node(outline).unwrap().role,
        SemanticsRole::Tree
    );
    expansion(&ui.tree, a, A::EXPAND, false);
    expansion(&ui.tree, a1, A::empty(), false);
    assert_eq!(
        ui.tree.style(parts.children).unwrap().display,
        Display::None
    );
    assert!(ui.tree.set_focus_in(ui.root, a));
    ui.focus_after(Arrow(Down), PLAIN, b);
    ui.focus_after(KeyCode::Home, PLAIN, a);
    ui.focus_after(Arrow(Right), PLAIN, a);
    expansion(&ui.tree, a, A::COLLAPSE, true);
    assert_eq!(
        ui.tree.style(parts.children).unwrap().display,
        Display::Flex
    );
    ui.focus_after(Arrow(Right), PLAIN, a1);
    ui.focus_after(Arrow(Right), PLAIN, a1);
    ui.focus_after(KeyCode::Character("*".into()), SHIFT, a1);
    expansion(&ui.tree, a2, A::COLLAPSE, true);
    expansion(&ui.tree, b, A::EXPAND, false);
    ui.focus_after(Arrow(Down), PLAIN, a2);
    ui.focus_after(Arrow(Right), PLAIN, a21);
    ui.focus_after(Arrow(Left), PLAIN, a2);
    ui.focus_after(Arrow(Left), PLAIN, a2);
    expansion(&ui.tree, a2, A::EXPAND, false);
    ui.focus_after(Arrow(Left), PLAIN, a);
    ui.focus_after(Arrow(Left), PLAIN, a);
    expansion(&ui.tree, a, A::EXPAND, false);

    ui.focus_after(KeyCode::Character("*".into()), SHIFT, a);
    for row in [a, b] {
        expansion(&ui.tree, row, A::COLLAPSE, true);
    }
    expansion(&ui.tree, a2, A::EXPAND, false);
    ui.tree.set_pseudo_state(a1, PseudoState::DISABLED, true);
    ui.focus_after(Arrow(Right), PLAIN, a2);

    let seat = SeatId(2);
    assert!(ui.tree.set_focus_for_seat(ui.root, seat, b));
    assert!(
        ui.send(InputEvent::Navigate {
            direction: Right,
            device: ActiveInputDevice::Gamepad,
            seat
        })
        .consumed
    );
    assert_eq!(ui.tree.focused_for_seat(seat), Some(b1));
    assert_eq!(
        ui.tree.active_input_device_for_seat(seat),
        ActiveInputDevice::Gamepad
    );
    assert_eq!(ui.tree.focused(), Some(a2));
}

#[test]
fn shift_range_and_primary_a_select_visible_enabled_rows() {
    use KeyCode::Arrow;
    use NavDirection::{Down, Up};

    let mut ui = Ui::new();
    let outline = ui.outline(
        vec![
            item("a", "Alpha", vec![]),
            item("b", "Beta", vec![item("hidden", "Hidden", vec![])]),
            item("disabled", "Disabled", vec![]),
            item("c", "Charlie", vec![]),
            item("d", "Delta", vec![]),
        ],
        SelectionMode::Multiple,
    );
    let [a, b, c, d, disabled, hidden] =
        ["a", "b", "c", "d", "disabled", "hidden"].map(|key| ui.row(outline, key));
    ui.tree
        .set_pseudo_state(disabled, PseudoState::DISABLED, true);
    assert!(ui.tree.set_focus_in(ui.root, b));
    let selection = |ui: &Ui, expected: &[NodeId]| {
        let selected = ui.widgets.tree_selection(outline).unwrap();
        assert_eq!(selected.len(), expected.len());
        for id in [a, b, c, d, disabled, hidden] {
            let selected_row = expected.contains(&id);
            assert_eq!(selected.contains(ui.tree.key(id).unwrap()), selected_row);
            assert_eq!(
                ui.tree.semantic_flags(id).contains(F::SELECTED),
                selected_row
            );
        }
    };
    ui.focus_after(Arrow(Down), SHIFT, c);
    selection(&ui, &[b, c]);
    ui.focus_after(Arrow(Down), SHIFT, d);
    selection(&ui, &[b, c, d]);
    ui.focus_after(Arrow(Up), SHIFT, c);
    selection(&ui, &[b, c]);
    ui.focus_after(KeyCode::Character("a".into()), Modifiers::PRIMARY, c);
    selection(&ui, &[a, b, c, d]);
    ui.focus_after(KeyCode::Space, PLAIN, c);
    selection(&ui, &[c]);

    let single = ui.outline(
        vec![item("x", "X", vec![]), item("y", "Y", vec![])],
        SelectionMode::Single,
    );
    let [x, y] = ["x", "y"].map(|key| ui.row(single, key));
    assert!(ui.tree.set_focus_in(ui.root, x));
    ui.focus_after(KeyCode::Space, PLAIN, x);
    ui.focus_after(Arrow(Down), SHIFT, y);
    assert!(
        !ui.key(KeyCode::Character("a".into()), Modifiers::PRIMARY)
            .consumed
    );
    assert!(ui.widgets.tree_selection(single).unwrap().contains("x"));
}

#[test]
fn typeahead_uses_label_prefixes_and_respects_keymap_precedence() {
    let mut ui = Ui::new();
    let outline = ui.outline(
        vec![
            item("a", "Alpine", vec![item("hidden", "Bread", vec![])]),
            item("disabled", "Branch", vec![]),
            item("x", "Beta", vec![]),
            item("y", "Bravo", vec![]),
            item("z", "Café", vec![]),
        ],
        SelectionMode::Multiple,
    );
    let [a, disabled, beta, bravo, cafe] =
        ["a", "disabled", "x", "y", "z"].map(|key| ui.row(outline, key));
    ui.tree
        .set_pseudo_state(disabled, PseudoState::DISABLED, true);
    assert!(ui.tree.set_focus_in(ui.root, a));
    let character = |text: &str| KeyCode::Character(text.into());
    ui.focus_after(character("B"), SHIFT, beta);
    ui.focus_after(character("r"), PLAIN, bravo);
    let _ = ui.tree.tick_caret(2.0);
    ui.focus_after(character("ca"), PLAIN, cafe);
    let _ = ui.tree.tick_caret(2.0);
    ui.focus_after(character("b"), PLAIN, beta);
    assert!(ui.widgets.tree_selection(outline).unwrap().is_empty());

    let key = KeyCode::Arrow(NavDirection::Down);
    ui.tree.keymap_mut().bind(KeyBinding {
        chord: KeyChord::Single(KeyStroke::logical(key.clone(), PLAIN)),
        context: None,
        action: ActionId(17),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
    });
    ui.focus_after(key, PLAIN, beta);
    assert!(matches!(
        ui.tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(17),
            ..
        }]
    ));
}

#[test]
fn home_end_and_page_keys_use_the_scroll_viewport_and_reveal_the_row() {
    let mut ui = Ui::new();
    let outline = ui.spawn(
        Primitive::TreeView(TreeView::new(
            (0..7)
                .map(|i| item(&i.to_string(), "Row", vec![]))
                .collect(),
            SelectionMode::Single,
        )),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(180.0);
            style.height = Length::Px(60.0);
            style.flex_shrink = 0.0;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let rows = std::array::from_fn::<_, 7, _>(|i| ui.row(outline, &i.to_string()));
    for (row, height) in rows
        .into_iter()
        .zip([15.0, 20.0, 25.0, 15.0, 20.0, 25.0, 20.0])
    {
        let group = ui.widgets.tree_row_parts(row).unwrap().group;
        ui.tree
            .node_mut(group)
            .and_then(|mut node| node.edit_style(|style| style.flex_shrink = 0.0))
            .unwrap();
        ui.tree
            .node_mut(row)
            .and_then(|mut node| node.edit_style(|style| style.height = Length::Px(height)))
            .unwrap();
    }
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([180.0, 200.0])));
    assert_eq!(ui.tree.scroll_limit(outline), [0.0, 80.0]);
    assert!(ui.tree.set_focus_in(ui.root, rows[0]));
    ui.focus_after(KeyCode::PageDown, PLAIN, rows[3]);
    assert_eq!(ui.tree.scroll_offset(outline)[1], 15.0);
    ui.focus_after(KeyCode::PageDown, PLAIN, rows[6]);
    ui.focus_after(KeyCode::PageDown, PLAIN, rows[6]);
    assert_eq!(ui.tree.scroll_offset(outline)[1], 80.0);
    ui.focus_after(KeyCode::PageUp, PLAIN, rows[3]);
    ui.focus_after(KeyCode::PageUp, PLAIN, rows[0]);
    assert_eq!(ui.tree.scroll_offset(outline)[1], 0.0);
    ui.focus_after(KeyCode::End, PLAIN, rows[6]);
    ui.focus_after(KeyCode::Home, PLAIN, rows[0]);
    assert_eq!(ui.tree.scroll_offset(outline)[1], 0.0);
}
