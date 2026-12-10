use fret_core::behaviors::{Interaction, Layer, LayerKind};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::semantics::{
    A11yChange, SemanticsActions as A, SemanticsFlags as F, SemanticsNode, SemanticsRole,
};
use fret_core::text::TextLayoutCache;
use fret_core::{
    AttrChannel, ChangeSource, NodeId, NodeKind, NodeStyle, PseudoState as P, SeatId, UiTree,
    UiValue,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

fn child(tree: &mut UiTree, parent: NodeId) -> NodeId {
    tree.spawn_child(parent, NodeKind::Box, NodeStyle::default())
        .unwrap()
}

fn dirty_pseudos(tree: &mut UiTree) -> Vec<NodeId> {
    let mut nodes: Vec<_> = tree.drain_pseudo_dirty(|_| true).collect();
    nodes.sort_unstable();
    nodes
}

#[test]
fn runtime_state_attributes_keep_channel_values_and_retire_with_the_node() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = "data-popup-open";
    let tooltip = tree.intern_state_attr_channel("Tooltip");
    let popover = tree.intern_state_attr_channel("Popover");
    assert_ne!(tooltip, AttrChannel::DEFAULT);
    assert_ne!(tooltip, popover);
    assert_eq!(tree.intern_state_attr_channel("Tooltip"), tooltip);
    tree.watch_state_attrs(node, [popup]);

    assert!(tree.set_state_attr(node, tooltip, popup, Some("true")));
    assert!(tree.set_state_attr(node, popover, popup, Some("mixed")));
    assert_eq!(
        tree.drain_state_attr_changes(|_| true).collect::<Vec<_>>(),
        [node]
    );
    assert!(tree.state_attr_matches(node, popup, Some("true")));
    assert!(tree.state_attr_matches(node, popup, Some("mixed")));
    assert!(tree.state_attr_matches(node, popup, None));
    assert_eq!(tree.state_attr(node, popup), Some("mixed"));
    assert!(!tree.set_state_attr(node, tooltip, popup, Some("true")));
    assert!(tree.drain_state_attr_changes(|_| true).next().is_none());
    assert!(tree.clear_state_attr_channel(node, popover));
    assert_eq!(tree.state_attr(node, popup), Some("true"));
    assert!(!tree.state_attr_matches(node, popup, Some("mixed")));

    assert!(tree.remove_subtree(node));
    let replacement = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert_eq!(tree.state_attr(replacement, popup), None);
    assert_eq!(tree.state_attr(node, popup), None);
    assert!(!tree.set_state_attr(node, tooltip, popup, Some("true")));
    assert!(tree.drain_state_attr_changes(|_| true).next().is_none());
}

#[test]
fn disabled_cascade_keeps_local_sources_and_only_dirties_changed_nodes() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let form = child(&mut tree, root);
    let field = child(&mut tree, form);
    let label = tree
        .spawn_child(field, NodeKind::Text("Name".into()), NodeStyle::default())
        .unwrap();
    let sibling = child(&mut tree, root);
    tree.node_mut(form)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|sem| sem.flags = F::DISABLED),
            ))
        })
        .unwrap();
    assert_eq!(dirty_pseudos(&mut tree), [form, field, label]);
    assert!(tree.pseudo_state(label).contains(P::DISABLED));
    assert!(!tree.pseudo_state(sibling).contains(P::DISABLED));

    assert!(
        tree.node_mut(field)
            .is_ok_and(|mut node| node.apply_property("disabled", &UiValue::Bool(true)))
    );
    assert!(dirty_pseudos(&mut tree).is_empty());
    let mut a11y = tree.subscribe_a11y();
    tree.node_mut(form)
        .and_then(|mut node| node.set_semantics(None))
        .unwrap();
    assert_eq!(dirty_pseudos(&mut tree), [form]);
    assert!(tree.pseudo_state(label).contains(P::DISABLED));
    assert!(tree.semantic_flags(label).contains(F::DISABLED));
    assert_eq!(
        a11y.pull(&tree).unwrap().collect::<Vec<_>>(),
        [(form, A11yChange::Full)]
    );

    assert!(
        tree.node_mut(field)
            .is_ok_and(|mut node| node.apply_property("disabled", &UiValue::Bool(false)))
    );
    assert_eq!(dirty_pseudos(&mut tree), [field, label]);
    assert!(!tree.semantic_flags(label).contains(F::DISABLED));

    tree.set_pseudo_state(form, P::DISABLED, true);
    let appended = child(&mut tree, form);
    assert!(tree.pseudo_state(appended).contains(P::DISABLED));
    tree.append_child(sibling, field).unwrap();
    assert!(!tree.pseudo_state(label).contains(P::DISABLED));
    tree.detach_subtree(appended).unwrap();
    assert!(!tree.pseudo_state(appended).contains(P::DISABLED));
}

#[test]
fn focus_within_keeps_shared_ancestors_for_all_seats_and_follows_reparenting() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let left = child(&mut tree, root);
    let right = child(&mut tree, root);
    let first = child(&mut tree, left);
    let second = child(&mut tree, left);
    let other_seat = SeatId(1);
    for target in [first, second] {
        tree.node_mut(target)
            .unwrap()
            .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
            .unwrap();
    }

    assert!(tree.set_focus_in(root, first));
    assert!(tree.set_focus_for_seat(root, other_seat, first));
    assert_eq!(dirty_pseudos(&mut tree), [root, left, first]);
    assert!(
        tree.pseudo_state(first)
            .contains(P::FOCUSED | P::FOCUS_WITHIN)
    );
    assert!(tree.pseudo_state(left).contains(P::FOCUS_WITHIN));
    assert!(!tree.pseudo_state(left).contains(P::FOCUSED));

    assert!(tree.set_focus_in(root, second));
    assert_eq!(dirty_pseudos(&mut tree), [second]);
    tree.append_child(right, second).unwrap();
    assert_eq!(tree.focused(), Some(second));
    assert_eq!(dirty_pseudos(&mut tree), [right]);
    tree.clear_focus_for_seat(other_seat);
    assert_eq!(dirty_pseudos(&mut tree), [left, first]);
    assert!(tree.pseudo_state(root).contains(P::FOCUS_WITHIN));

    assert!(tree.remove_subtree(second));
    assert_eq!(tree.focused(), Some(first));
    assert_eq!(dirty_pseudos(&mut tree), [left, right, first]);
    tree.clear_focus_for_seat(SeatId::PRIMARY);
    assert_eq!(tree.focused(), None);
    assert_eq!(dirty_pseudos(&mut tree), [root, left, first]);
    assert!(!tree.pseudo_state(root).contains(P::FOCUS_WITHIN));
}

#[test]
fn semantic_states_remain_independent_and_read_only_keeps_focus_and_copy() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let description = child(&mut tree, root);
    let field = tree
        .spawn_child(
            root,
            NodeKind::Text("value".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    let role = SemanticsRole::from_name("spinbutton").unwrap();
    tree.node_mut(field)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(role).with(|node| {
                node.described_by = Some(description);
                node.flags = F::INVALID;
            })))
        })
        .unwrap();
    tree.set_text_input(field, Some(Default::default()));
    assert!(tree.set_focus_in(root, field));
    assert!(tree.is_text_editing(field));

    let states = P::READ_ONLY | P::CHECKED | P::SELECTED | P::INDETERMINATE | P::OPEN;
    tree.set_pseudo_state(field, states, true);
    assert_eq!(std::mem::size_of::<P>(), 4);
    assert!(
        tree.pseudo_state(field)
            .contains(states | P::INVALID | P::FOCUSED)
    );
    let node = tree.semantic_node(field).unwrap();
    assert_eq!(node.role, SemanticsRole::SpinButton);
    assert_eq!(node.described_by, Some(description));
    assert!(
        node.flags.contains(
            F::READ_ONLY | F::CHECKED | F::SELECTED | F::MIXED | F::EXPANDED | F::INVALID
        )
    );
    assert!(!node.actions.contains(A::EDIT_TEXT));
    assert_eq!(tree.focused(), Some(field));
    assert!(!tree.is_text_editing(field));
    assert!(tree.set_text_selection_utf16(field, [0, 5]));
    assert_eq!(tree.copy_selection(root), Some("value"));
    assert!(!tree.paste_text(root, "new", ChangeSource::Keyboard));

    tree.set_pseudo_state(field, P::INDETERMINATE | P::OPEN, false);
    let state = tree.pseudo_state(field);
    assert!(state.contains(P::INVALID | P::SELECTED | P::FOCUSED | P::READ_ONLY));
    assert!(!state.intersects(P::INDETERMINATE | P::OPEN));
}

#[test]
fn layers_inherit_read_only_and_disabled_from_their_presenting_surface() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    let field = tree
        .spawn_child(
            popup,
            NodeKind::Text("value".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(field, Some(Default::default()));

    tree.set_pseudo_state(root, P::DISABLED, true);
    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    assert!(tree.pseudo_state(field).contains(P::DISABLED));
    tree.set_pseudo_state(root, P::DISABLED, false);
    assert!(tree.set_focus_in(root, field));
    assert!(tree.is_text_editing(field));

    tree.set_pseudo_state(root, P::READ_ONLY, true);
    assert!(tree.pseudo_state(field).contains(P::READ_ONLY));
    assert!(tree.semantic_flags(field).contains(F::READ_ONLY));
    assert!(!tree.is_text_editing(field));
    assert_eq!(tree.focused(), Some(field));
}

#[test]
fn opening_and_exiting_a_layer_tracks_focus_without_intercepting_input_during_exit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let background = child(&mut tree, root);
    let owner = child(&mut tree, root);
    let popup = child(&mut tree, owner);
    let item = child(&mut tree, popup);
    tree.node_mut(item)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
        .unwrap();
    for id in [root, background, popup, item] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
            .unwrap();
    }
    tree.node_mut(background)
        .and_then(|mut node| node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All))
        .unwrap();
    tree.node_mut(popup)
        .and_then(|mut node| node.edit_style(|style| style.background = Color::WHITE))
        .unwrap();
    assert!(tree.set_focus_in(root, item));
    assert!(tree.pseudo_state(owner).contains(P::FOCUS_WITHIN));
    tree.open_layer(root, Layer::new(popup, LayerKind::Modal))
        .unwrap();
    assert!(tree.set_focus_in(root, item));
    assert!(tree.pseudo_state(root).contains(P::FOCUS_WITHIN));
    assert!(tree.pseudo_state(popup).contains(P::OPEN | P::FOCUS_WITHIN));
    assert!(!tree.pseudo_state(owner).contains(P::FOCUS_WITHIN));
    assert_eq!(tree.hit_test(root, [5.0, 5.0]), Some(item));

    tree.set_pseudo_state(popup, P::EXITING, true);
    assert!(tree.pseudo_state(popup).contains(P::OPEN | P::EXITING));
    assert!(
        !tree
            .pseudo_state(popup)
            .intersects(P::DISABLED | P::FOCUS_WITHIN)
    );
    assert_eq!(tree.focused(), Some(background));
    assert_eq!(tree.hit_test(root, [5.0, 5.0]), Some(background));
    assert!(!tree.can_interact_in(root, item, Interaction::Focus));
    assert!(tree.semantic_flags(item).contains(F::HIDDEN));
    assert!(tree.semantic_node(item).unwrap().actions.is_empty());

    let mut text = TextLayoutCache::new();
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(
        draw.commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE))
    );
    assert!(tree.close_layer(popup));
    assert!(!tree.pseudo_state(popup).contains(P::OPEN));
    assert!(tree.pseudo_state(popup).contains(P::EXITING));
}

#[test]
fn exiting_an_empty_modal_restores_focus_before_the_layer_closes() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trigger = child(&mut tree, surface);
    tree.node_mut(trigger)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
        .unwrap();
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(tree.set_focus_in(surface, trigger));
    tree.open_layer(surface, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused(), Some(modal));

    tree.set_pseudo_state(modal, P::EXITING, true);
    assert_eq!(tree.focused(), Some(trigger));
    assert!(tree.layers().contains(modal));
    assert!(tree.pseudo_state(surface).contains(P::FOCUS_WITHIN));
}
