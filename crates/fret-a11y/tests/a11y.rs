use std::sync::Arc;

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::accesskit::{
    Action, ActionData, ActionRequest, Affine, Node, NodeId as AccessId, Role, TextPosition,
    TextSelection, TreeId, TreeUpdate, Uuid,
};
use fret_a11y::{Accessibility, ActionResult, GraftTarget};
use fret_core::{
    ActionId, ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, NodeId, NodeKind,
    NodeStyle, PathId, PseudoState, UiAction, UiTree, UiValue, WriteBinding,
    behaviors::{Layer, LayerKind},
    layout::Display,
    paint::{PaintCache, extract_draw_list},
    semantics::{
        SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsNumeric,
        SemanticsRole,
    },
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_render::{DrawList, Rect};

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

fn access_id(bridge: &Accessibility, id: NodeId) -> AccessId {
    bridge.published_id(id).unwrap()
}

fn node(update: &TreeUpdate, id: AccessId) -> &Node {
    &update.nodes.iter().find(|(key, _)| *key == id).unwrap().1
}

fn contains(bridge: &Accessibility, update: &TreeUpdate, id: NodeId) -> bool {
    bridge
        .published_id(id)
        .is_some_and(|id| update.nodes.iter().any(|(key, _)| *key == id))
}

fn spawn_box(tree: &mut UiTree) -> NodeId {
    tree.spawn(NodeKind::Box, NodeStyle::default())
}

#[test]
fn layers_are_not_published_while_their_surface_is_hidden_or_disabled() {
    for (display, flags) in [
        (Display::None, SemanticsFlags::empty()),
        (Display::Flex, SemanticsFlags::HIDDEN),
        (Display::Flex, SemanticsFlags::DISABLED),
    ] {
        let mut tree = UiTree::new();
        let root = spawn_box(&mut tree);
        let popup = spawn_box(&mut tree);
        let item = spawn_input(&mut tree, popup, "inside");
        tree.node_mut(root)
            .and_then(|mut node| node.edit_style(|style| style.display = display))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::default().with(|node| node.flags = flags),
                ))
            })
            .unwrap();
        tree.open_layer(root, Layer::new(popup, LayerKind::Modal))
            .unwrap();
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let mut text = TextLayoutCache::new();

        let unavailable = update(&mut bridge, &tree, root, &mut text);
        assert!(!contains(&bridge, &unavailable, popup) && !contains(&bridge, &unavailable, item));
        assert_eq!(unavailable.focus, AccessId(0));
        assert_eq!(
            bridge.action(&mut tree, request(&bridge, item, Action::Focus, None)),
            ActionResult::Ignored
        );

        tree.node_mut(root)
            .and_then(|mut node| node.edit_style(|style| style.display = Display::Flex))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
        let available = update(&mut bridge, &tree, root, &mut text);
        assert!(contains(&bridge, &available, popup) && contains(&bridge, &available, item));
    }
}

fn spawn_input(tree: &mut UiTree, parent: NodeId, value: &str) -> NodeId {
    let input = tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(parent, input).unwrap();
    tree.set_text_input(input, Some(Default::default()));
    input
}

fn update(
    bridge: &mut Accessibility,
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
) -> TreeUpdate {
    let updates = bridge.update(
        tree,
        root,
        text,
        GraftTarget {
            tree_id: TreeId::ROOT,
            scale: 1.0,
        },
    );
    let [update]: [TreeUpdate; 1] = updates.try_into().unwrap();
    update
}

fn request(
    bridge: &Accessibility,
    id: NodeId,
    action: Action,
    data: Option<ActionData>,
) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: bridge.published_id(id).unwrap_or(AccessId(u64::MAX)),
        data,
    }
}

#[test]
fn accessibility_projects_wrapped_text_before_any_paint_extraction() {
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "AA\nAA\nAA");
    let _ = tree.node_mut(input).is_ok_and(|mut node| {
        node.apply_property("width", &fret_core::UiValue::Length(Length::Px(160.0)))
    });
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut text, 1.0));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let published = update(&mut bridge, &tree, root, &mut text);
    let runs: Vec<_> = node(&published, access_id(&bridge, input))
        .children()
        .iter()
        .map(|&id| node(&published, id))
        .collect();
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|run| run.role() == Role::TextRun));
    assert_eq!(
        runs.iter()
            .filter_map(|run| run.value())
            .collect::<String>(),
        "AA\nAA\nAA"
    );
    assert!(runs[2].bounds().unwrap().y0 > runs[0].bounds().unwrap().y0);
}

#[test]
fn typing_retires_text_run_ids_and_updates_the_changed_line_geometry() {
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
    use fret_core::text::TextEditConfig;

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "ac\nnorth");
    tree.set_text_input(
        input,
        Some(TextEditConfig::default().with(|c| c.multiline = true)),
    );
    tree.node_mut(input)
        .and_then(|mut node| node.edit_style(|s| s.width = Length::Px(240.0)))
        .unwrap();
    assert!(tree.set_focus_in(root, input));
    assert!(tree.set_text_selection_utf16(input, [1; 2]));
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    let viewport = ViewportMetrics::new([240.0, 100.0]);
    tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let &[mut first, mut second] = node(&initial, access_id(&bridge, input)).children() else {
        panic!("expected two source lines");
    };
    let unchanged_line = node(&initial, second);
    let mut right = node(&initial, first).bounds().unwrap().x1;
    let mut source = String::from("ac\n");
    for (i, ch) in "WifXY".chars().enumerate() {
        assert!(
            tree.dispatch(
                root,
                InputEvent::TextCommit(ch.to_string().into()),
                Default::default()
            )
            .consumed
        );
        tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
        source.insert(i + 1, ch);
        let delta = update(&mut bridge, &tree, root, &mut text);
        let &[new_first, new_second] = node(&delta, access_id(&bridge, input)).children() else {
            panic!("expected two source lines");
        };
        assert!(![first, second].contains(&new_first));
        assert!(![first, second].contains(&new_second));
        [first, second] = [new_first, new_second];
        assert_eq!(node(&delta, second), unchanged_line);
        let run = node(&delta, first);
        assert_eq!(run.value(), Some(source.as_str()));
        let positions = run.character_positions().unwrap();
        let widths = run.character_widths().unwrap();
        assert_eq!(positions.len(), i + 4);
        assert_eq!(positions.len(), widths.len());
        assert!(widths[i + 1] > 0.0);
        assert!(positions[i + 2] > positions[i + 1]);
        assert!(run.bounds().unwrap().x1 > right);
        right = run.bounds().unwrap().x1;
    }
}

#[test]
fn bidi_runs_have_individual_boxes_and_a_trailing_newline_has_a_phantom_run() {
    use fret_a11y::accesskit::TextDirection;
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
    use fret_core::text::TextEditConfig;

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let value = "AZ אבג cd\r\n";
    let input = spawn_input(&mut tree, root, value);
    tree.set_text_input(
        input,
        Some(TextEditConfig::default().with(|c| c.multiline = true)),
    );
    tree.node_mut(input)
        .and_then(|mut node| node.edit_style(|s| s.width = Length::Px(240.0)))
        .unwrap();
    assert!(tree.set_focus_in(root, input));
    let end = value.encode_utf16().count();
    assert!(tree.set_text_selection_utf16(input, [end; 2]));
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])).with_text(&mut text, 1.0));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let field = node(&initial, access_id(&bridge, input));
    let &[left, rtl, right, phantom] = field.children() else {
        panic!("expected three directional runs and an empty trailing run");
    };
    let [left, rtl, right, empty] = [left, rtl, right, phantom].map(|id| node(&initial, id));
    assert_eq!(rtl.value(), Some("אבג"));
    assert_eq!(rtl.text_direction(), Some(TextDirection::RightToLeft));
    assert_eq!(left.text_direction(), Some(TextDirection::LeftToRight));
    assert_eq!(rtl.character_lengths(), &[2; 3]);
    let rtl_box = rtl.bounds().unwrap();
    assert!(left.bounds().unwrap().x1 <= rtl_box.x0 + 0.01);
    assert!(rtl_box.x1 <= right.bounds().unwrap().x0 + 0.01);
    let positions = rtl.character_positions().unwrap();
    let widths = rtl.character_widths().unwrap();
    assert!(positions.windows(2).all(|w| w[0] < w[1]));
    assert!((f64::from(positions[2] + widths[2]) - rtl_box.width()).abs() < 0.01);
    assert_eq!(right.character_lengths().last(), Some(&2));
    assert_eq!(right.next_on_line(), None);
    assert_eq!(empty.value(), Some(""));
    assert!(empty.bounds().unwrap().y0 > rtl_box.y0);
    assert_eq!(
        field.text_selection().unwrap().focus,
        TextPosition {
            node: phantom,
            character_index: 0
        }
    );
}

#[test]
fn bidi_selection_has_separate_boxes_for_visually_disjoint_ltr_runs() {
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let value = "AZ אבג 123 cd";
    let input = spawn_input(&mut tree, root, value);
    tree.node_mut(input)
        .and_then(|mut node| node.edit_style(|s| s.width = Length::Px(240.0)))
        .unwrap();
    assert!(tree.set_focus_in(root, input));
    let digit_start = value[..value.find("123").unwrap()].encode_utf16().count();
    assert!(tree.set_text_selection_utf16(input, [digit_start, value.encode_utf16().count()]));

    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])).with_text(&mut text, 1.25));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let consumer = Tree::new(initial, true);
    let get = |id| {
        consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap()
    };
    let field = get(access_id(&bridge, input));
    let selection = field.text_selection().unwrap();
    assert_eq!(field.document_range().text(), value);
    assert_eq!(selection.text(), "123 cd");
    let boxes = selection.bounding_boxes();
    let [digits_box, tail_box] = boxes.as_slice() else {
        panic!("a selection separated by the Hebrew run needs two boxes, got {boxes:?}");
    };

    let [prefix, hebrew, digits, tail] = field.data().children() else {
        panic!("expected four runs in logical order");
    };
    assert_eq!(get(*digits).data().value(), Some("123"));
    assert_eq!(get(*tail).data().value(), Some(" cd"));
    let hebrew_box = get(*hebrew).bounding_box().unwrap();
    assert!(digits_box.x1 <= hebrew_box.x0 + 0.01);
    assert!(hebrew_box.x1 <= tail_box.x0 + 0.01);
    for id in [prefix, hebrew, digits, tail] {
        let run = get(*id);
        let data = run.data();
        let bounds = data.bounds().unwrap();
        let positions = data.character_positions().unwrap();
        let widths = data.character_widths().unwrap();
        assert!(bounds.x0 < bounds.x1 && bounds.y0 < bounds.y1);
        assert_eq!(positions.len(), data.character_lengths().len());
        assert_eq!(positions.len(), widths.len());
        assert!(positions.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(positions.iter().zip(widths).all(|(&x, &width)| {
            x >= 0.0 && width >= 0.0 && f64::from(x + width) <= bounds.width() + 0.01
        }));
    }
}

#[test]
fn accesskit_round_trips_both_affinities_at_a_soft_wrap_boundary() {
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
    use fret_core::text::{Affinity, TextEditConfig};
    use fret_core::{KeyCode, KeyStroke, Modifiers};

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let field = spawn_input(&mut tree, root, "aa aa aa aa");
    tree.set_text_input(
        field,
        Some(TextEditConfig::default().with(|c| c.multiline = true)),
    );
    tree.node_mut(field)
        .and_then(|mut node| node.edit_style(|s| s.width = Length::Px(40.0)))
        .unwrap();
    assert!(tree.set_focus_in(root, field));
    assert!(tree.set_text_selection_utf16(field, [1; 2]));
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut text, 1.0));
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::End, Modifiers::default()),
                repeat: false,
            },
            Default::default()
        )
        .consumed
    );
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut published = update(&mut bridge, &tree, root, &mut text);
    let boundary = tree.text_edit(field).unwrap().caret_utf16();
    let position = |update: &TreeUpdate, field_id, affinity| {
        let runs = node(update, field_id).children();
        match affinity {
            Affinity::Upstream => TextPosition {
                node: runs[0],
                character_index: node(update, runs[0]).character_lengths().len(),
            },
            Affinity::Downstream => TextPosition {
                node: runs[1],
                character_index: 0,
            },
        }
    };
    assert_eq!(
        node(&published, access_id(&bridge, field))
            .text_selection()
            .unwrap()
            .focus,
        position(&published, access_id(&bridge, field), Affinity::Upstream)
    );
    for affinity in [Affinity::Downstream, Affinity::Upstream] {
        let current = position(&published, access_id(&bridge, field), affinity);
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    &bridge,
                    field,
                    Action::SetTextSelection,
                    Some(ActionData::SetTextSelection(TextSelection {
                        anchor: current,
                        focus: current,
                    }))
                )
            ),
            ActionResult::Handled
        );
        let edit = tree.text_edit(field).unwrap();
        assert_eq!(edit.caret_utf16(), boundary);
        assert_eq!(edit.visual_selection()[1].affinity, affinity);
        published = update(&mut bridge, &tree, root, &mut text);
        assert_eq!(
            node(&published, access_id(&bridge, field))
                .text_selection()
                .unwrap()
                .focus,
            position(&published, access_id(&bridge, field), affinity)
        );
    }
}

#[test]
fn update_factory_can_be_polled_twice_and_does_not_route_to_other_trees() {
    let mut first = UiTree::new();
    let mut second = UiTree::new();
    let root = spawn_box(&mut first);
    let foreign_root = spawn_box(&mut second);
    let input = spawn_input(&mut first, root, "first");
    let foreign = spawn_input(&mut second, foreign_root, "foreign");
    assert_eq!((root, input), (foreign_root, foreign));
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let target = GraftTarget {
        tree_id: TreeId(Uuid::from_u128(7)),
        scale: 1.0,
    };
    let mut sent = Vec::new();
    bridge.update_if_active(&first, root, &mut text, target, |produce| {
        let update = produce();
        let duplicate = produce();
        assert_eq!(
            (duplicate.tree_id, duplicate.focus),
            (update.tree_id, update.focus)
        );
        assert!(duplicate.nodes.is_empty() && duplicate.tree.is_none());
        sent.push(update);
    });
    assert_eq!(sent.len(), 3);
    assert_eq!(
        node(&sent[1], access_id(&bridge, input)).value(),
        Some("first")
    );
    let mut focus = request(&bridge, input, Action::Focus, None);
    focus.target_tree = target.tree_id;
    assert_eq!(
        bridge.action(&mut second, focus.clone()),
        ActionResult::Ignored
    );
    assert_eq!(second.focused(), None);
    assert_eq!(bridge.action(&mut first, focus), ActionResult::Handled);
    assert_eq!(first.focused(), Some(input));
}

#[test]
fn inactive_projection_skips_updates_and_activation_reads_the_current_snapshot() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let sibling = spawn_box(&mut tree);
    let button = spawn_box(&mut tree);
    tree.append_child(root, sibling).unwrap();
    tree.append_child(root, button).unwrap();
    tree.set_click_action(button, Some(ActionId(1)));
    let mut bridge = Accessibility::default();
    let mut text = TextLayoutCache::new();
    tree.clear_dirty();
    assert!(
        bridge
            .update(
                &tree,
                root,
                &mut text,
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0
                }
            )
            .is_empty()
    );
    bridge.set_active(true);
    let first = update(&mut bridge, &tree, root, &mut text);
    let window = first.tree.as_ref().unwrap().root;
    assert_eq!(first.focus, window);
    assert_eq!(node(&first, window).role(), Role::Window);
    assert_eq!(node(&first, window).children(), &[access_id(&bridge, root)]);
    assert_eq!(
        node(&first, access_id(&bridge, button)).role(),
        Role::Button
    );
    assert!(node(&first, access_id(&bridge, button)).supports_action(Action::Click));
    tree.node_mut(button)
        .and_then(|mut node| node.set_bounds(Rect::new(12.0, 8.0, 40.0, 16.0)))
        .unwrap();
    tree.clear_dirty();
    let delta = update(&mut bridge, &tree, root, &mut text);
    assert!(delta.tree.is_none());
    assert_eq!(delta.nodes.len(), 1);
    let button_node = node(&delta, access_id(&bridge, button));
    assert_eq!(
        button_node.bounds(),
        Some(accesskit::Rect::new(0.0, 0.0, 40.0, 16.0))
    );
    assert_eq!(
        button_node
            .transform()
            .map(|transform| transform.transform_rect_bbox(button_node.bounds().unwrap())),
        Some(accesskit::Rect::new(12.0, 8.0, 52.0, 24.0))
    );
    assert!(
        bridge
            .update(
                &tree,
                root,
                &mut text,
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0
                }
            )
            .is_empty()
    );

    bridge.set_active(false);
    tree.node_mut(sibling)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 4.0, 6.0, 8.0)))
        .unwrap();
    assert!(
        bridge
            .update(
                &tree,
                root,
                &mut text,
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0
                }
            )
            .is_empty()
    );
    bridge.set_active(true);
    let reactivated = update(&mut bridge, &tree, root, &mut text);
    assert!(reactivated.tree.is_some());
    assert_eq!(
        node(&reactivated, access_id(&bridge, sibling)).bounds(),
        Some(accesskit::Rect::new(0.0, 0.0, 6.0, 8.0))
    );
}

#[test]
fn two_consumers_of_the_same_root_get_the_same_coalesced_change() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "initial");
    let mut text = TextLayoutCache::new();
    let mut first = Accessibility::default();
    let mut second = Accessibility::default();
    first.set_active(true);
    second.set_active(true);
    let _ = update(&mut first, &tree, root, &mut text);
    let _ = update(&mut second, &tree, root, &mut text);

    tree.node_mut(input)
        .and_then(|mut node| node.set_text("intermediate"))
        .unwrap();
    tree.node_mut(input)
        .and_then(|mut node| node.set_text("final"))
        .unwrap();
    let target = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let shared = &tree;
    let first_delta = first.update(shared, root, &mut text, target);
    let second_delta = second.update(shared, root, &mut text, target);
    for (bridge, delta) in [(&first, &first_delta), (&second, &second_delta)] {
        let [delta] = delta.as_slice() else {
            panic!("each consumer must independently receive one update");
        };
        assert!(delta.tree.is_none());
        assert_eq!(node(delta, access_id(bridge, input)).value(), Some("final"));
        assert_eq!(
            delta
                .nodes
                .iter()
                .filter(|(id, _)| *id == access_id(bridge, input))
                .count(),
            1
        );
    }
}

#[test]
fn consumers_on_separate_roots_do_not_consume_each_others_updates() {
    let mut tree = UiTree::new();
    let first_root = spawn_box(&mut tree);
    let second_root = spawn_box(&mut tree);
    let first_input = spawn_input(&mut tree, first_root, "first");
    let second_input = spawn_input(&mut tree, second_root, "second");
    let mut text = TextLayoutCache::new();
    let mut first = Accessibility::default();
    let mut second = Accessibility::default();
    first.set_active(true);
    second.set_active(true);
    let _ = update(&mut first, &tree, first_root, &mut text);
    let _ = update(&mut second, &tree, second_root, &mut text);

    tree.node_mut(first_input)
        .and_then(|mut node| node.set_text("first changed"))
        .unwrap();
    tree.node_mut(second_input)
        .and_then(|mut node| node.set_text("second changed"))
        .unwrap();
    let first_delta = update(&mut first, &tree, first_root, &mut text);
    assert_eq!(
        node(&first_delta, access_id(&first, first_input)).value(),
        Some("first changed")
    );
    assert!(!contains(&first, &first_delta, second_input));
    let second_delta = update(&mut second, &tree, second_root, &mut text);
    assert_eq!(
        node(&second_delta, access_id(&second, second_input)).value(),
        Some("second changed")
    );
    assert!(!contains(&second, &second_delta, first_input));
}

#[test]
fn a_lagged_projection_rebuilds_against_the_latest_topology() {
    use fret_core::semantics::A11yChange;

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let removed = spawn_input(&mut tree, root, "removed");
    let stable = spawn_input(&mut tree, root, "stable");
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let window = window_id(&initial);
    let run = node(&initial, access_id(&bridge, stable)).children()[0];
    let removed_id = access_id(&bridge, removed);
    let mut consumer = Tree::new(initial, true);
    let mut fast = tree.subscribe_a11y();

    assert!(tree.remove_subtree(removed));
    let new = spawn_input(&mut tree, root, "new");
    assert!(
        fast.pull(&tree)
            .unwrap()
            .any(|entry| entry == (removed, A11yChange::Removed))
    );
    for batch in 0..16 {
        for offset in 0..512 {
            tree.node_mut(stable)
                .and_then(|mut node| {
                    node.set_bounds(Rect::new((batch * 512 + offset + 1) as f32, 0.0, 0.0, 0.0))
                })
                .unwrap();
        }
        assert!(
            fast.pull(&tree)
                .unwrap()
                .eq([(stable, A11yChange::Transform)])
        );
    }

    let snapshot = update(&mut bridge, &tree, root, &mut text);
    assert!(!contains(&bridge, &snapshot, removed));
    assert_eq!(
        node(&snapshot, window).children(),
        &[access_id(&bridge, root)]
    );
    assert_eq!(
        node(&snapshot, access_id(&bridge, root)).children(),
        &[access_id(&bridge, stable), access_id(&bridge, new)]
    );
    assert_eq!(
        node(&snapshot, access_id(&bridge, stable)).children(),
        &[run]
    );
    assert_eq!(
        node(&snapshot, access_id(&bridge, new)).value(),
        Some("new")
    );
    consumer.update_and_process_changes(snapshot, &mut IgnoreChanges);
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(removed_id, TreeId::ROOT)
            .is_none()
    );
    tree.node_mut(new)
        .and_then(|mut node| node.set_text("next"))
        .unwrap();
    let delta = update(&mut bridge, &tree, root, &mut text);
    assert!(!contains(&bridge, &delta, stable));
    assert_eq!(node(&delta, access_id(&bridge, new)).value(), Some("next"));
}

#[test]
fn a_lagged_projection_reattaches_children_when_shown_again() {
    use fret_core::semantics::A11yLagged;

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let [stable, no_display, hidden, debug, exiting, popup] = std::array::from_fn(|_| {
        tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap()
    });
    let descendant = tree
        .spawn_child(no_display, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let window = window_id(&initial);
    let mut consumer = Tree::new(initial, true);
    let mut witness = tree.subscribe_a11y();
    let children = |consumer: &Tree, parent| {
        consumer
            .state()
            .node_by_tree_local_id(parent, TreeId::ROOT)
            .unwrap()
            .children()
            .map(|child| child.locate().0)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        children(&consumer, access_id(&bridge, root)),
        [stable, no_display, hidden, debug, exiting, popup].map(|id| access_id(&bridge, id))
    );
    let retired =
        [no_display, descendant, hidden, debug, exiting, popup].map(|id| access_id(&bridge, id));

    tree.node_mut(no_display)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
        .unwrap();
    for (child, flags) in [
        (hidden, SemanticsFlags::HIDDEN),
        (debug, SemanticsFlags::DEBUG_OVERLAY),
    ] {
        tree.node_mut(child)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::default().with(|sem| sem.flags = flags)))
            })
            .unwrap();
    }
    tree.set_pseudo_state(exiting, PseudoState::EXITING, true);
    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    assert!(tree.close_layer(popup));
    for offset in 1..=8192 {
        tree.node_mut(stable)
            .and_then(|mut node| node.set_bounds(Rect::new(offset as f32, 0.0, 0.0, 0.0)))
            .unwrap();
    }
    assert!(matches!(witness.pull(&tree), Err(A11yLagged)));

    let snapshot = update(&mut bridge, &tree, root, &mut text);
    consumer.update_and_process_changes(snapshot, &mut IgnoreChanges);
    assert_eq!(
        children(&consumer, access_id(&bridge, root)),
        [access_id(&bridge, stable)]
    );
    for id in retired {
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(id, TreeId::ROOT)
                .is_none()
        );
    }

    tree.node_mut(no_display)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::Flex))
        .unwrap();
    for child in [hidden, debug] {
        tree.node_mut(child)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
    }
    tree.set_pseudo_state(exiting, PseudoState::EXITING, false);
    let shown = update(&mut bridge, &tree, root, &mut text);
    consumer.update_and_process_changes(shown, &mut IgnoreChanges);
    assert_eq!(
        children(&consumer, access_id(&bridge, root)),
        [stable, no_display, hidden, debug, exiting].map(|id| access_id(&bridge, id))
    );
    assert_eq!(
        children(&consumer, access_id(&bridge, no_display)),
        [access_id(&bridge, descendant)]
    );

    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    let reopened = update(&mut bridge, &tree, root, &mut text);
    consumer.update_and_process_changes(reopened, &mut IgnoreChanges);
    assert_eq!(
        children(&consumer, window),
        [root, popup].map(|id| access_id(&bridge, id))
    );
}

#[test]
fn a_one_pixel_splitter_move_only_publishes_the_two_changed_layout_nodes() {
    check_splitter_move(Some(200.0), 0.0, 2);
}

#[test]
fn an_auto_sized_splitter_root_publishes_its_real_resize() {
    check_splitter_move(None, 1.0, 3);
}

fn check_splitter_move(root_height: Option<f32>, root_growth: f32, change_count: usize) {
    use fret_core::layout::{FlexDirection, LayoutPass, Length, ViewportMetrics};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = root_height.map_or(Length::Auto, Length::Px);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let splitter = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.height = Length::Px(10.0)),
        )
        .unwrap();
    tree.node_mut(splitter)
        .and_then(|mut node| node.set_semantics(Some(SemanticsNode::new(SemanticsRole::Splitter))))
        .unwrap();
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.flex_direction = FlexDirection::Column;
                style.height = Length::Px(128.0);
            }),
        )
        .unwrap();
    let last = (0..128)
        .map(|_| {
            tree.spawn_child(
                panel,
                NodeKind::Box,
                NodeStyle::default().with(|style| style.height = Length::Px(1.0)),
            )
            .unwrap()
        })
        .last()
        .unwrap();
    let viewport = ViewportMetrics::new([80.0, 200.0]);
    tree.layout(LayoutPass::new(viewport));
    let original_root = tree.local_bounds(root).unwrap();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let mut consumer = Tree::new(update(&mut bridge, &tree, root, &mut text), true);
    let last_id = access_id(&bridge, last);
    let bottom = |consumer: &Tree| {
        consumer
            .state()
            .node_by_tree_local_id(last_id, TreeId::ROOT)
            .unwrap()
            .bounding_box()
            .unwrap()
    };
    let original = bottom(&consumer);

    tree.node_mut(splitter)
        .and_then(|mut node| node.edit_style(|style| style.height = Length::Px(11.0)))
        .unwrap();
    tree.layout(LayoutPass::new(viewport));
    let delta = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        tree.local_bounds(root).unwrap().height,
        original_root.height + root_growth
    );
    assert_eq!(delta.nodes.len(), change_count);
    assert_eq!(contains(&bridge, &delta, root), root_growth != 0.0);
    assert!(contains(&bridge, &delta, splitter) && contains(&bridge, &delta, panel));
    assert_eq!(node(&delta, access_id(&bridge, panel)).children().len(), 1);
    if root_growth != 0.0 {
        let bounds = node(&delta, access_id(&bridge, root)).bounds().unwrap();
        assert_eq!(
            bounds.y1 - bounds.y0,
            f64::from(original_root.height + root_growth)
        );
    }
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    assert_eq!(bottom(&consumer), original + accesskit::Vec2::new(0.0, 1.0));
}

#[test]
fn wide_geometry_shells_preserve_existing_children_when_the_group_changes() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let retained = spawn_input(&mut tree, root, "retained");
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut consumer = Tree::new(update(&mut bridge, &tree, root, &mut text), true);
    let others: Vec<_> = (0..64)
        .map(|_| {
            tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
                .unwrap()
        })
        .collect();
    let retained_id = access_id(&bridge, retained);
    let value = |consumer: &Tree| {
        consumer
            .state()
            .node_by_tree_local_id(retained_id, TreeId::ROOT)
            .unwrap()
            .value()
    };

    let expanded = update(&mut bridge, &tree, root, &mut text);
    consumer.update_and_process_changes(expanded, &mut IgnoreChanges);
    assert_eq!(value(&consumer).as_deref(), Some("retained"));
    for node in others {
        assert!(tree.remove_subtree(node));
    }
    let contracted = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&contracted, access_id(&bridge, root)).children(),
        &[access_id(&bridge, retained)]
    );
    consumer.update_and_process_changes(contracted, &mut IgnoreChanges);
    assert_eq!(value(&consumer).as_deref(), Some("retained"));
}

#[test]
fn an_open_layer_inherits_privacy_from_its_physical_owner() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let owner = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let popup = tree
        .spawn_child(owner, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.node_mut(popup)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|sem| sem.label = Some("private panel".into())),
            ))
        })
        .unwrap();
    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let initial = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&initial, access_id(&bridge, popup)).label(),
        Some("private panel")
    );

    tree.node_mut(owner)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|sem| sem.flags = SemanticsFlags::SECRET),
            ))
        })
        .unwrap();
    let redacted = update(&mut bridge, &tree, root, &mut text);
    assert!(
        contains(&bridge, &redacted, popup),
        "the layer must lose its old public label"
    );
    assert_eq!(node(&redacted, access_id(&bridge, popup)).label(), None);

    tree.node_mut(owner)
        .and_then(|mut node| node.set_semantics(None))
        .unwrap();
    let restored = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&restored, access_id(&bridge, popup)).label(),
        Some("private panel")
    );
}

#[test]
fn scroll_and_transform_project_incrementally_across_ten_thousand_text_rows() {
    use fret_core::layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
    use fret_core::{PointerId, Transform2d};

    #[derive(Default)]
    struct Changes(usize);

    impl TreeChangeHandler for Changes {
        fn node_added(&mut self, _: &NodeRef) {
            panic!("geometry updates must preserve topology");
        }
        fn node_removed(&mut self, _: &NodeRef) {
            panic!("geometry updates must preserve topology");
        }
        fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {
            self.0 += 1;
        }
        fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    }

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(128.0);
            style.height = Length::Px(80.0);
            style.flex_direction = FlexDirection::Column;
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    let rows: Vec<_> = (0..10_000)
        .map(|i| {
            let id = tree.spawn(
                NodeKind::Text(format!("Row {i}").into()),
                NodeStyle::default().with(|style| {
                    style.height = Length::Px(20.0);
                    style.flex_shrink = 0.0;
                }),
            );
            tree.append_child(root, id).unwrap();
            id
        })
        .collect();
    tree.layout(LayoutPass::new(ViewportMetrics::new([128.0, 80.0])));
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let root_node = node(&initial, access_id(&bridge, root));
    assert!(root_node.clips_children());
    let [scroll] = root_node.children() else {
        panic!("expected one scroll projection");
    };
    let scroll = *scroll;
    let contents = node(&initial, scroll).children()[0];
    assert_eq!(node(&initial, contents).children().len(), 10_000);
    let row = rows[2];
    let run = node(&initial, access_id(&bridge, row)).children()[0];
    assert_eq!(node(&initial, run).role(), Role::TextRun);
    let mut consumer = Tree::new(initial, true);
    let box_for = |consumer: &Tree, id| {
        consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap()
            .bounding_box()
            .unwrap()
    };
    let original = box_for(&consumer, run);
    assert!(original.y0 >= 40.0 && original.y0 < 60.0);

    let _ = tree.dispatch(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [0.0, 1.0],
            modifiers: Default::default(),
            point: [5.0, 5.0],
        },
        Default::default(),
    );
    assert_eq!(tree.scroll_offset(root), [0.0, 1.0]);
    let delta = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(delta.nodes.len(), 2);
    assert_eq!(node(&delta, access_id(&bridge, root)).scroll_y(), Some(1.0));
    let projection = node(&delta, scroll);
    assert_eq!(projection.children(), &[contents]);
    assert_eq!(
        projection.transform(),
        Some(&Affine::translate((0.0, -1.0)))
    );
    let mut changes = Changes::default();
    consumer.update_and_process_changes(delta, &mut changes);
    assert_eq!(changes.0, 2);
    assert_eq!(box_for(&consumer, access_id(&bridge, row)).y0, 39.0);
    assert_eq!(
        box_for(&consumer, run),
        original + accesskit::Vec2::new(0.0, -1.0)
    );

    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [3.0, 4.0],
                ..Default::default()
            })
        })
        .unwrap();
    let delta = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(delta.nodes.len(), 1);
    assert_eq!(node(&delta, access_id(&bridge, root)).children(), &[scroll]);
    consumer.update_and_process_changes(delta, &mut changes);
    assert_eq!(changes.0, 3);
    assert_eq!(
        box_for(&consumer, run),
        original + accesskit::Vec2::new(3.0, 3.0)
    );
}

#[test]
fn scroll_range_updates_when_content_grows_at_the_zero_offset() {
    use fret_core::layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(100.0);
            s.height = Length::Px(50.0);
            s.flex_direction = FlexDirection::Column;
            s.overflow_y = Overflow::Scroll;
        }),
    );
    let child = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.height = Length::Px(80.0);
            s.flex_shrink = 0.0;
        }),
    );
    tree.append_child(root, child).unwrap();
    let viewport = ViewportMetrics::new([100.0, 50.0]);
    tree.layout(LayoutPass::new(viewport));
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let viewport_node = node(&initial, access_id(&bridge, root));
    let scroll = viewport_node.children()[0];
    assert_eq!(viewport_node.scroll_y_max(), Some(30.0));
    tree.node_mut(child)
        .and_then(|mut node| node.edit_style(|s| s.height = Length::Px(150.0)))
        .unwrap();
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    let delta = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&delta, access_id(&bridge, root)).scroll_y_max(),
        Some(100.0)
    );
    assert!(delta.nodes.iter().all(|(id, _)| *id != scroll));
}

#[test]
fn scrollbar_relative_actions_and_projection_follow_the_live_viewport() {
    use fret_core::{
        layout::{LayoutPass, Length, Overflow, ViewportMetrics},
        semantics::Orientation,
    };

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let viewport = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(120.0);
                style.height = Length::Px(100.0);
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    let content = tree
        .spawn_child(
            viewport,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(120.0);
                style.height = Length::Px(200.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let track = spawn_box(&mut tree);
    tree.append_child(root, track).unwrap();
    tree.node_mut(track)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(SemanticsRole::ScrollBar).with(
                |sem| {
                    sem.orientation = Some(Orientation::Vertical);
                    sem.controls.push(viewport);
                    sem.actions = SemanticsActions::INCREMENT | SemanticsActions::DECREMENT;
                    sem.numeric = Some(SemanticsNumeric {
                        value: 0.0,
                        min: 0.0,
                        max: 100.0,
                        step: 40.0,
                    });
                },
            )))
        })
        .unwrap();
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([300.0, 200.0])));
    };
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(viewport), [0.0, 100.0]);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let first = update(&mut bridge, &tree, root, &mut text);
    let published = node(&first, access_id(&bridge, track));
    assert_eq!(published.numeric_value(), Some(0.0));
    assert_eq!(published.max_numeric_value(), Some(100.0));

    tree.node_mut(content)
        .and_then(|mut node| node.edit_style(|style| style.height = Length::Px(400.0)))
        .unwrap();
    layout(&mut tree);
    assert!(tree.set_scroll_offset(viewport, [0.0, 280.0]));
    for (action, capability, value) in [
        (Action::Increment, SemanticsActions::INCREMENT, 300.0),
        (Action::Decrement, SemanticsActions::DECREMENT, 240.0),
    ] {
        assert_eq!(
            bridge.action(&mut tree, request(&bridge, track, action, None)),
            ActionResult::Widget(SemanticActionRequest {
                target: track,
                semantics_id: tree.semantics_id(track),
                action: capability,
                numeric: Some(value)
            })
        );
    }
    let next = update(&mut bridge, &tree, root, &mut text);
    let published = node(&next, access_id(&bridge, track));
    assert_eq!(published.numeric_value(), Some(280.0));
    assert_eq!(published.max_numeric_value(), Some(300.0));
    assert!(tree.set_scroll_offset(viewport, [0.0, 260.0]));
    let scrolled = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&scrolled, access_id(&bridge, track)).numeric_value(),
        Some(260.0)
    );
    assert!(!contains(&bridge, &scrolled, content));

    tree.node_mut(content)
        .and_then(|mut node| node.edit_style(|style| style.height = Length::Px(50.0)))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_offset(viewport), [0.0; 2]);
    assert_eq!(
        bridge.action(&mut tree, request(&bridge, track, Action::Increment, None)),
        ActionResult::Ignored
    );
    let empty = update(&mut bridge, &tree, root, &mut text);
    let published = node(&empty, access_id(&bridge, track));
    assert_eq!(published.max_numeric_value(), Some(0.0));
    assert!(!published.supports_action(Action::Increment));
}

#[test]
fn scroll_into_view_hints_align_only_the_requested_physical_edges() {
    use fret_a11y::accesskit::ScrollHint;
    use fret_core::layout::{LayoutPass, Length, Overflow, Position, ViewportMetrics};

    let sized = |size| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(size);
            style.height = Length::Px(size);
            style.flex_shrink = 0.0;
        })
    };
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        sized(100.0).with(|style| {
            style.overflow_x = Overflow::Scroll;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let content = tree.spawn_child(root, NodeKind::Box, sized(300.0)).unwrap();
    let target = tree
        .spawn_child(
            content,
            NodeKind::Box,
            sized(20.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.left = Some(Length::Px(120.0));
                style.inset.top = Length::Px(140.0);
            }),
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let _ = update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
    for (hint, expected) in [
        (ScrollHint::TopLeft, [120.0, 140.0]),
        (ScrollHint::BottomRight, [40.0, 60.0]),
        (ScrollHint::TopEdge, [80.0, 140.0]),
        (ScrollHint::BottomEdge, [80.0, 60.0]),
        (ScrollHint::LeftEdge, [120.0, 80.0]),
        (ScrollHint::RightEdge, [40.0, 80.0]),
    ] {
        assert!(tree.set_scroll_offset(root, [80.0; 2]));
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    &bridge,
                    target,
                    Action::ScrollIntoView,
                    Some(ActionData::ScrollHint(hint))
                )
            ),
            ActionResult::Handled,
        );
        assert_eq!(tree.scroll_offset(root), expected, "{hint:?}");
    }
}

#[test]
fn descendant_actions_follow_ancestor_context_bindings_and_scroll_policy() {
    use fret_core::EventKind;
    use fret_core::layout::Overflow;

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let group = spawn_box(&mut tree);
    let row = spawn_box(&mut tree);
    tree.append_child(root, group).unwrap();
    tree.append_child(group, row).unwrap();
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    assert!(!node(&initial, access_id(&bridge, row)).supports_action(Action::ShowContextMenu));
    assert!(!node(&initial, access_id(&bridge, row)).supports_action(Action::ScrollIntoView));
    tree.set_event_actions(root, &[(EventKind::ContextMenu, ActionId(9))]);
    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|s| s.overflow_y = Overflow::Scroll))
        .unwrap();
    let available = update(&mut bridge, &tree, root, &mut text);
    let projected = node(&available, access_id(&bridge, row));
    assert!(projected.supports_action(Action::ShowContextMenu));
    assert!(projected.supports_action(Action::ScrollIntoView));

    tree.node_mut(group)
        .and_then(|mut node| node.edit_style(|s| s.stop_propagation = true))
        .unwrap();
    let blocked = update(&mut bridge, &tree, root, &mut text);
    assert!(!node(&blocked, access_id(&bridge, row)).supports_action(Action::ShowContextMenu));
    tree.set_event_actions(group, &[(EventKind::ContextMenu, ActionId(10))]);
    let local = update(&mut bridge, &tree, root, &mut text);
    assert!(node(&local, access_id(&bridge, row)).supports_action(Action::ShowContextMenu));
    tree.set_event_actions(group, &[]);
    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|s| s.overflow_y = Overflow::Visible))
        .unwrap();
    let removed = update(&mut bridge, &tree, root, &mut text);
    let projected = node(&removed, access_id(&bridge, row));
    assert!(!projected.supports_action(Action::ShowContextMenu));
    assert!(!projected.supports_action(Action::ScrollIntoView));
}

#[test]
fn moving_and_hiding_subtrees_updates_parents_and_external_label_references() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let left = spawn_box(&mut tree);
    let right = spawn_box(&mut tree);
    let branch = spawn_box(&mut tree);
    let label = tree.spawn(NodeKind::Text("Name".into()), NodeStyle::default());
    tree.append_child(root, left).unwrap();
    tree.append_child(root, right).unwrap();
    tree.append_child(branch, label).unwrap();
    tree.node_mut(left)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.labelled_by = Some(label);
            })))
        })
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &tree, root, &mut text);
    assert!(!contains(&bridge, &first, branch));
    assert!(
        node(&first, access_id(&bridge, left))
            .labelled_by()
            .is_empty()
    );

    tree.append_child(left, branch).unwrap();
    let mounted = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&mounted, access_id(&bridge, left)).children(),
        &[access_id(&bridge, branch)]
    );
    assert_eq!(
        node(&mounted, access_id(&bridge, left)).labelled_by(),
        &[access_id(&bridge, label)]
    );
    assert_eq!(
        node(&mounted, access_id(&bridge, label)).value(),
        Some("Name")
    );

    tree.append_child(right, branch).unwrap();
    let moved = update(&mut bridge, &tree, root, &mut text);
    assert!(node(&moved, access_id(&bridge, left)).children().is_empty());
    assert_eq!(
        node(&moved, access_id(&bridge, right)).children(),
        &[access_id(&bridge, branch)]
    );
    assert!(!contains(&bridge, &moved, root));

    tree.node_mut(branch)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::DEBUG_OVERLAY;
            })))
        })
        .unwrap();
    tree.node_mut(label)
        .and_then(|mut node| node.set_text("Debug only"))
        .unwrap();
    let hidden = update(&mut bridge, &tree, root, &mut text);
    assert!(
        node(&hidden, access_id(&bridge, left))
            .labelled_by()
            .is_empty()
    );
    assert!(
        node(&hidden, access_id(&bridge, right))
            .children()
            .is_empty()
    );
    assert!(!contains(&bridge, &hidden, branch) && !contains(&bridge, &hidden, label));
    assert!(hidden.nodes.iter().all(|(id, _)| id.0 >> 63 == 0));

    tree.node_mut(branch)
        .and_then(|mut node| node.set_semantics(None))
        .unwrap();
    let shown = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&shown, access_id(&bridge, right)).children(),
        &[access_id(&bridge, branch)]
    );
    assert_eq!(
        node(&shown, access_id(&bridge, left)).labelled_by(),
        &[access_id(&bridge, label)]
    );
    assert_eq!(
        node(&shown, access_id(&bridge, label)).value(),
        Some("Debug only")
    );

    tree.node_mut(branch)
        .and_then(|mut node| {
            node.set_style(NodeStyle::default().with(|style| {
                style.display = Display::None;
            }))
        })
        .unwrap();
    let hidden = update(&mut bridge, &tree, root, &mut text);
    assert!(
        node(&hidden, access_id(&bridge, right))
            .children()
            .is_empty()
    );
    assert!(!contains(&bridge, &hidden, branch));
    tree.node_mut(branch)
        .and_then(|mut node| node.set_style(NodeStyle::default()))
        .unwrap();
    update(&mut bridge, &tree, root, &mut text);

    assert!(tree.remove_subtree(branch));
    let removed = update(&mut bridge, &tree, root, &mut text);
    assert!(
        node(&removed, access_id(&bridge, left))
            .labelled_by()
            .is_empty()
    );
    assert!(
        node(&removed, access_id(&bridge, right))
            .children()
            .is_empty()
    );
    assert!(!contains(&bridge, &removed, branch) && !contains(&bridge, &removed, label));
    assert!(tree.remove_subtree(root));
    let removed_root = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(removed_root.nodes.len(), 1);
    assert!(node(&removed_root, window_id(&first)).children().is_empty());
}

fn window_id(update: &TreeUpdate) -> AccessId {
    update.tree.as_ref().unwrap().root
}

#[test]
fn scroll_updates_preserve_child_topology_and_labels_in_the_same_frame() {
    use fret_core::{
        PointerId,
        layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let panel = spawn_box(&mut tree);
    let label = tree.spawn(NodeKind::Text("Panel name".into()), NodeStyle::default());
    let child = spawn_box(&mut tree);
    let spacer = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(100.0);
            style.flex_shrink = 0.0;
        }),
    );
    tree.append_child(root, panel).unwrap();
    tree.append_child(root, label).unwrap();
    tree.append_child(panel, spacer).unwrap();
    tree.append_child(panel, child).unwrap();
    tree.node_mut(panel)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(SemanticsRole::Button).with(
                |node| {
                    node.labelled_by = Some(label);
                },
            )))
        })
        .unwrap();
    tree.node_mut(panel)
        .and_then(|mut node| {
            node.set_style(NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(50.0);
                style.flex_direction = FlexDirection::Column;
                (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            }))
        })
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let window = window_id(&initial);
    let panel_id = access_id(&bridge, panel);
    let mut child_id = access_id(&bridge, child);
    let scroll = node(&initial, panel_id).children()[0];
    let contents = node(&initial, scroll).children()[0];
    let mut consumer = Tree::new(initial, true);

    let mut publish = |bridge: &mut Accessibility, tree: &UiTree, consumer: &mut Tree| {
        let delta = update(bridge, tree, root, &mut text);
        let ids: std::collections::HashSet<_> = delta.nodes.iter().map(|(id, _)| id).collect();
        assert_eq!(ids.len(), delta.nodes.len());
        consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    };
    let scroll_to = |tree: &mut UiTree, offset: f32| {
        let mut cursor = tree.subscribe_a11y();
        let delta = offset - tree.scroll_offset(panel)[1];
        let _ = tree.dispatch(
            root,
            InputEvent::Wheel {
                id: PointerId::Mouse,
                delta: [0.0, delta],
                modifiers: Default::default(),
                point: [5.0, 5.0],
            },
            Default::default(),
        );
        assert_eq!(tree.scroll_offset(panel), [0.0, offset]);
        assert_eq!(
            cursor
                .pull(tree)
                .unwrap()
                .find_map(|(id, change)| (id == panel).then_some(change)),
            Some(fret_core::semantics::A11yChange::Transform)
        );
    };
    let parent = |consumer: &Tree, id| {
        consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .and_then(|node| node.parent())
            .map(|node| node.locate().0)
    };
    let projected_label = |consumer: &Tree| {
        consumer
            .state()
            .node_by_tree_local_id(panel_id, TreeId::ROOT)
            .unwrap()
            .label()
    };

    for (display, offset, expected_parent) in [
        (Display::None, 1.0, None),
        (Display::Flex, 2.0, Some(contents)),
    ] {
        tree.node_mut(child)
            .and_then(|mut node| {
                node.set_style(NodeStyle::default().with(|style| {
                    style.display = display;
                }))
            })
            .unwrap();
        scroll_to(&mut tree, offset);
        publish(&mut bridge, &tree, &mut consumer);
        if expected_parent.is_some() {
            child_id = access_id(&bridge, child);
        }
        assert_eq!(parent(&consumer, child_id), expected_parent);
        assert_eq!(projected_label(&consumer).as_deref(), Some("Panel name"));
    }

    scroll_to(&mut tree, 3.0);
    tree.open_layer(root, Layer::new(child, LayerKind::Popover))
        .unwrap();
    publish(&mut bridge, &tree, &mut consumer);
    assert_eq!(parent(&consumer, access_id(&bridge, child)), Some(window));
    assert!(tree.close_layer(child));
    publish(&mut bridge, &tree, &mut consumer);

    for (flag, offset) in [(SemanticsFlags::SECRET, 4.0), (SemanticsFlags::HIDDEN, 6.0)] {
        tree.node_mut(label)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::default().with(|node| {
                    node.flags = flag;
                })))
            })
            .unwrap();
        scroll_to(&mut tree, offset);
        publish(&mut bridge, &tree, &mut consumer);
        assert_eq!(projected_label(&consumer), None);
        tree.node_mut(label)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
        scroll_to(&mut tree, offset + 1.0);
        publish(&mut bridge, &tree, &mut consumer);
        assert_eq!(projected_label(&consumer).as_deref(), Some("Panel name"));
    }
    let label_id = access_id(&bridge, label);
    assert!(tree.remove_subtree(label));
    scroll_to(&mut tree, 8.0);
    publish(&mut bridge, &tree, &mut consumer);
    assert_eq!(projected_label(&consumer), None);
    assert_eq!(parent(&consumer, label_id), None);
}

#[test]
fn accessibility_focuses_and_edits_a_different_root_from_the_last_pointer_event() {
    use fret_core::PointerId;
    let mut tree = UiTree::new();
    let first = spawn_box(&mut tree);
    let second = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, second, "before");
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &tree, second, &mut text);
    let move_mouse = InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [1.0, 1.0],
        point: [1.0, 1.0],
    };
    let _ = tree.dispatch(first, move_mouse.clone(), Default::default());
    assert_eq!(
        bridge.action(&mut tree, request(&bridge, input, Action::Focus, None)),
        ActionResult::Handled
    );
    assert_eq!(tree.focused(), Some(input));
    assert!(tree.is_text_editing(input));

    let _ = tree.dispatch(first, move_mouse, Default::default());
    assert_eq!(
        bridge.action(
            &mut tree,
            request(
                &bridge,
                input,
                Action::SetValue,
                Some(ActionData::Value("更新".into()))
            )
        ),
        ActionResult::TextEdited(input)
    );
    assert_eq!(tree.kind(input), Some(&NodeKind::Text("更新".into())));
    assert!(tree.is_text_editing(input));
}

#[test]
fn disabled_read_only_text_does_not_offer_accessible_selection() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let editor = spawn_input(&mut tree, root, "selectable");
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    for disabled in [false, true] {
        let mut flags = SemanticsFlags::READ_ONLY;
        flags.set(SemanticsFlags::DISABLED, disabled);
        tree.node_mut(editor)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::default().with(|node| {
                    node.flags = flags;
                })))
            })
            .unwrap();
        let delta = update(&mut bridge, &tree, root, &mut text);
        let projected = node(&delta, access_id(&bridge, editor));
        assert_eq!(projected.is_disabled(), disabled);
        assert_eq!(
            projected.supports_action(Action::SetTextSelection),
            !disabled
        );
        let selection = *projected.text_selection().unwrap();
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    &bridge,
                    editor,
                    Action::SetTextSelection,
                    Some(ActionData::SetTextSelection(selection))
                )
            ),
            if disabled {
                ActionResult::Ignored
            } else {
                ActionResult::Handled
            }
        );
    }
}

#[test]
fn an_unblocking_popover_accepts_accesskit_actions_above_a_trapped_modal_or_menu() {
    use fret_core::behaviors::FocusScope;

    for kind in [LayerKind::Modal, LayerKind::Menu] {
        let mut tree = UiTree::new();
        let root = spawn_box(&mut tree);
        let background = spawn_input(&mut tree, root, "background");
        let modal = spawn_box(&mut tree);
        let blocked = spawn_input(&mut tree, modal, "behind");
        tree.set_focus_scope(
            modal,
            Some(FocusScope {
                trap: true,
                ..Default::default()
            }),
        );
        tree.open_layer(
            root,
            Layer::new(modal, kind).with(|layer| {
                layer.block_shortcuts = true;
            }),
        )
        .unwrap();
        assert_eq!(tree.focused(), Some(blocked));
        let popover = spawn_box(&mut tree);
        let editor = spawn_input(&mut tree, popover, "front");
        tree.open_layer(
            root,
            Layer::new(popover, LayerKind::Popover).with(|layer| {
                layer.anchor = Some(blocked);
            }),
        )
        .unwrap();
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
        assert_eq!(
            bridge.action(&mut tree, request(&bridge, editor, Action::Focus, None)),
            ActionResult::Handled
        );
        assert_eq!(tree.focused(), Some(editor));
        assert!(tree.is_text_editing(editor));
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    &bridge,
                    editor,
                    Action::SetValue,
                    Some(ActionData::Value("new".into()))
                )
            ),
            ActionResult::TextEdited(editor)
        );
        assert_eq!(tree.kind(editor), Some(&NodeKind::Text("new".into())));
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    &bridge,
                    background,
                    Action::SetValue,
                    Some(ActionData::Value("unexpected".into()))
                )
            ),
            ActionResult::Ignored
        );
        assert_eq!(
            tree.kind(background),
            Some(&NodeKind::Text("background".into()))
        );
        assert!(tree.close_layer(popover));
        assert_eq!(tree.focused(), Some(blocked));
    }
}

#[test]
fn detached_modal_enters_and_leaves_the_native_root() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let dialog = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, dialog, "modal");
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &tree, root, &mut text);
    assert!(!contains(&bridge, &first, dialog));
    tree.open_layer(
        root,
        Layer::new(dialog, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    let opened = update(&mut bridge, &tree, root, &mut text);
    let window = window_id(&first);
    assert_eq!(
        node(&opened, window).children(),
        &[access_id(&bridge, dialog)]
    );
    assert!(node(&opened, access_id(&bridge, dialog)).is_modal());
    assert_eq!(opened.focus, access_id(&bridge, input));
    assert!(tree.close_layer(dialog));
    let closed = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        node(&closed, window).children(),
        &[access_id(&bridge, root)]
    );
    assert_eq!(closed.focus, window);
    assert!(!contains(&bridge, &closed, dialog) && !contains(&bridge, &closed, input));
}

#[test]
fn submenu_layers_follow_their_logical_menu_item_in_incremental_updates() {
    use fret_core::{
        Transform2d,
        behaviors::{Placement, PlacementTarget},
        layout::{LayoutPass, Length, ViewportMetrics},
        semantics::ControlSemantics,
    };

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let dialog = spawn_box(&mut tree);
    let menu = spawn_box(&mut tree);
    let trigger = spawn_box(&mut tree);
    let submenu = spawn_box(&mut tree);
    let item = spawn_input(&mut tree, submenu, "submenu item");
    tree.append_child(menu, trigger).unwrap();
    tree.append_child(trigger, submenu).unwrap();
    tree.park_layer(submenu).unwrap();
    let set_role = |tree: &mut UiTree, id, role| {
        tree.node_mut(id)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(role).with(|sem| {
                if id == trigger {
                    sem.controls = vec![submenu];
                }
            })))
            .unwrap();
    };
    set_role(&mut tree, menu, SemanticsRole::Menu);
    set_role(&mut tree, submenu, SemanticsRole::Menu);
    set_role(&mut tree, trigger, SemanticsRole::MenuItem);
    for id in [dialog, menu, trigger, submenu] {
        tree.node_mut(id)
            .unwrap()
            .edit_style(|style| {
                style.width = Length::Px(80.0);
                style.height = Length::Px(60.0);
            })
            .unwrap();
    }
    tree.node_mut(trigger)
        .unwrap()
        .set_transform(Transform2d {
            scale: [2.0, 2.0],
            ..Default::default()
        })
        .unwrap();
    tree.open_layer(root, Layer::new(dialog, LayerKind::Modal))
        .unwrap();
    tree.open_layer(
        root,
        Layer::new(menu, LayerKind::Menu).with(|layer| layer.parent_layer = Some(dialog)),
    )
    .unwrap();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let viewport = ViewportMetrics::new([320.0, 240.0]);
    tree.layout(LayoutPass::new(viewport));
    let initial = update(&mut bridge, &tree, root, &mut text);
    let window = window_id(&initial);
    let mut consumer = Tree::new(initial, true);
    let submenu_layer = Layer::new(submenu, LayerKind::Menu).with(|layer| {
        layer.parent_layer = Some(menu);
        layer.anchor = Some(trigger);
        layer.placement = Some(Placement::default());
        layer.placement_target = Some(PlacementTarget::Point([120.0, 80.0]));
        layer.initial_focus = Some(item);
    });
    tree.open_layer(root, submenu_layer).unwrap();
    tree.layout(LayoutPass::new(viewport));

    let opened = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(opened.focus, access_id(&bridge, item));
    assert_eq!(
        node(&opened, window).children(),
        [dialog, menu].map(|id| access_id(&bridge, id))
    );
    assert_eq!(
        node(&opened, access_id(&bridge, trigger)).children(),
        [access_id(&bridge, submenu)]
    );
    assert_eq!(
        node(&opened, access_id(&bridge, trigger)).controls(),
        [access_id(&bridge, submenu)]
    );
    consumer.update_and_process_changes(opened, &mut IgnoreChanges);
    let popup = consumer
        .state()
        .node_by_tree_local_id(access_id(&bridge, submenu), TreeId::ROOT)
        .unwrap();
    assert_eq!(
        popup.parent().unwrap().locate().0,
        access_id(&bridge, trigger)
    );
    let rect = tree.visual_bounds(submenu).unwrap();
    assert_eq!(
        popup.bounding_box(),
        Some(fret_a11y::accesskit::Rect::new(
            f64::from(rect.x),
            f64::from(rect.y),
            f64::from(rect.x + rect.width),
            f64::from(rect.y + rect.height),
        ))
    );

    set_role(&mut tree, trigger, SemanticsRole::Group);
    let reparented = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(reparented.focus, access_id(&bridge, item));
    assert!(!contains(&bridge, &reparented, item));
    consumer.update_and_process_changes(reparented, &mut IgnoreChanges);
    let popup = consumer
        .state()
        .node_by_tree_local_id(access_id(&bridge, submenu), TreeId::ROOT)
        .unwrap();
    assert_eq!(popup.parent().unwrap().locate().0, access_id(&bridge, menu));

    set_role(&mut tree, trigger, SemanticsRole::MenuItem);
    let restored = update(&mut bridge, &tree, root, &mut text);
    consumer.update_and_process_changes(restored, &mut IgnoreChanges);

    tree.set_control_semantics(
        trigger,
        Some(ControlSemantics {
            role: SemanticsRole::MenuItem,
            aria_disabled: true,
            controls: vec![submenu],
            ..Default::default()
        }),
    );
    assert_eq!(tree.focused(), Some(item));
    let disabled_ancestor = update(&mut bridge, &tree, root, &mut text);
    assert_eq!(disabled_ancestor.focus, access_id(&bridge, menu));
    consumer.update_and_process_changes(disabled_ancestor, &mut IgnoreChanges);

    let submenu_id = access_id(&bridge, submenu);
    assert!(tree.close_layer(submenu));
    let closed = update(&mut bridge, &tree, root, &mut text);
    assert!(
        node(&closed, access_id(&bridge, trigger))
            .children()
            .is_empty()
    );
    assert!(
        node(&closed, access_id(&bridge, trigger))
            .controls()
            .is_empty()
    );
    consumer.update_and_process_changes(closed, &mut IgnoreChanges);
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(submenu_id, TreeId::ROOT)
            .is_none()
    );
}

#[test]
fn static_separator_projects_horizontal_without_adjustment_actions() {
    let mut tree = UiTree::new();
    let separator = spawn_box(&mut tree);
    let semantics = |role| {
        SemanticsNode::new(role).with(|sem| {
            sem.actions = SemanticsActions::SET_VALUE
                | SemanticsActions::INCREMENT
                | SemanticsActions::DECREMENT;
            sem.numeric = Some(SemanticsNumeric {
                value: 4.0,
                min: 0.0,
                max: 10.0,
                step: 1.0,
            });
        })
    };
    tree.node_mut(separator)
        .unwrap()
        .set_semantics(Some(semantics(SemanticsRole::Separator)))
        .unwrap();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let initial = update(&mut bridge, &tree, separator, &mut text);
    let projected = node(&initial, access_id(&bridge, separator));
    assert_eq!(projected.role(), Role::Splitter);
    assert_eq!(
        projected.orientation(),
        Some(fret_a11y::accesskit::Orientation::Horizontal)
    );
    assert_eq!(projected.numeric_value(), None);
    for (action, data) in [
        (Action::SetValue, Some(ActionData::NumericValue(5.0))),
        (Action::Increment, None),
        (Action::Decrement, None),
    ] {
        assert!(!projected.supports_action(action));
        assert_eq!(
            bridge.action(&mut tree, request(&bridge, separator, action, data)),
            ActionResult::Ignored
        );
    }

    tree.node_mut(separator)
        .unwrap()
        .set_semantics(Some(semantics(SemanticsRole::Splitter)))
        .unwrap();
    let delta = update(&mut bridge, &tree, separator, &mut text);
    let splitter = node(&delta, access_id(&bridge, separator));
    assert_eq!(splitter.numeric_value(), Some(4.0));
    assert!(splitter.supports_action(Action::Increment));
}

#[test]
fn splits_visual_lines_into_grapheme_runs_and_round_trips_selection() {
    let value = format!("{} e\u{301} {} 👩‍🚀\r\n猫", "a".repeat(251), "x".repeat(10));
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, &value);
    let mut text = TextLayoutCache::new();
    let fonts = text.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    tree.node_mut(input)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 15.0, 16_000.0, 300.0)))
        .unwrap();
    tree.set_focus(Some(input));
    let end = value[..value.find('\r').unwrap()].encode_utf16().count();
    assert!(tree.set_text_selection_utf16(input, [252, end]));
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut DrawList::new(),
    );

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut text);
    let input_node = node(&initial, access_id(&bridge, input));
    let &[first, second, last] = input_node.children() else {
        panic!("expected three text runs")
    };
    let runs = [first, second, last].map(|id| node(&initial, id));
    assert!([first, second, last].iter().all(|id| id.0 >> 63 == 1));
    assert!(runs.iter().all(|node| node.role() == Role::TextRun));
    assert!(
        runs.iter()
            .all(|node| node.character_lengths().len() <= usize::from(u8::MAX))
    );
    assert_eq!(
        runs.iter()
            .map(|node| node.value().unwrap())
            .collect::<String>(),
        value
    );
    assert_eq!(runs[0].character_lengths().len(), usize::from(u8::MAX));
    assert_eq!(runs[0].character_lengths()[252], 3);
    assert_eq!(runs[0].word_starts(), &[0, 252, 254]);
    assert!(!runs[1].word_starts().contains(&0));
    assert_eq!(runs[1].character_lengths().last(), Some(&2));
    assert_eq!(runs[0].next_on_line(), Some(second));
    assert_eq!(runs[1].previous_on_line(), Some(first));
    assert_eq!(runs[1].next_on_line(), None);
    assert!(runs[2].bounds().unwrap().y0 > runs[0].bounds().unwrap().y0);
    let selection = *input_node.text_selection().unwrap();
    assert_eq!(
        selection.anchor,
        TextPosition {
            node: first,
            character_index: 252
        }
    );
    assert_eq!(
        selection.focus,
        TextPosition {
            node: second,
            character_index: 11
        }
    );

    let position = TextPosition {
        node: last,
        character_index: 1,
    };
    let reversed = TextSelection {
        anchor: position,
        focus: selection.anchor,
    };
    let previous = access_id(&bridge, input);
    let action = request(
        &bridge,
        input,
        Action::SetTextSelection,
        Some(ActionData::SetTextSelection(reversed)),
    );
    assert_eq!(bridge.action(&mut tree, action), ActionResult::Handled);
    assert_eq!(
        tree.selected_range_utf16(input),
        Some(fret_core::Utf16Range::new(
            252,
            value.encode_utf16().count()
        ))
    );
    assert_eq!(tree.text_edit(input).unwrap().caret_utf16(), 252);
    let delta = update(&mut bridge, &tree, root, &mut text);
    let updated = node(&delta, access_id(&bridge, input));
    let &[new_first, new_second, new_last] = updated.children() else {
        panic!("expected three republished text runs")
    };
    assert_ne!(access_id(&bridge, input), previous);
    assert_eq!(delta.nodes.len(), 5);
    assert_eq!(
        node(&delta, access_id(&bridge, root)).children()[0],
        access_id(&bridge, input)
    );
    assert_ne!(new_first, first);
    assert_ne!(new_second, second);
    assert_ne!(new_last, last);
    assert_eq!(
        updated.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition {
                node: new_last,
                ..reversed.anchor
            },
            focus: TextPosition {
                node: new_first,
                ..reversed.focus
            },
        })
    );
}

#[test]
fn consumer_word_navigation_crosses_full_text_runs_in_both_directions() {
    const WORDS: usize = 102;
    const WORD: &str = "word ";
    // 512 graphemes also put the document end at index 256 with the old chunk size.
    let value = WORD.repeat(WORDS) + "go";
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, &value);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
    let consumer = accesskit_consumer::Tree::new(initial, true);
    let input = consumer
        .state()
        .node_by_tree_local_id(access_id(&bridge, input), TreeId::ROOT)
        .unwrap();
    assert!(input.supports_text_ranges());

    let start = input.document_start();
    let end = input.document_end();
    let mut forward = start;
    for word in 1..=WORDS {
        forward = forward.forward_to_word_start();
        assert_eq!(forward.to_global_usv_index(), word * WORD.len());
    }
    assert_eq!(forward.forward_to_word_start(), end);
    assert_eq!(end.forward_to_word_start(), end);

    let mut backward = end;
    for word in (0..=WORDS).rev() {
        backward = backward.biased_to_end().backward_to_word_start();
        assert_eq!(backward.to_global_usv_index(), word * WORD.len());
    }
    assert_eq!(backward, start);
    assert_eq!(start.backward_to_word_start(), start);
}

#[test]
fn a_word_split_at_grapheme_255_has_no_extra_word_boundary() {
    let value = "word ".repeat(50) + "fourteen next";
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, &value);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let update = update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
    let runs = node(&update, access_id(&bridge, input)).children();
    assert_eq!(node(&update, runs[0]).character_lengths().len(), 255);
    assert_eq!(node(&update, runs[1]).word_starts(), &[4]);
    let consumer = accesskit_consumer::Tree::new(update, true);
    let input = consumer
        .state()
        .node_by_tree_local_id(access_id(&bridge, input), TreeId::ROOT)
        .unwrap();
    let mut word = input.document_start();
    for _ in 0..50 {
        word = word.forward_to_word_start();
    }
    assert_eq!(word.to_global_usv_index(), 250);
    let next = word.forward_to_word_start();
    assert_eq!(next.to_global_usv_index(), 259);
    assert_eq!(next.backward_to_word_start(), word);
    let mut character = word;
    for i in 251..=257 {
        character = character.forward_to_character_start();
        assert_eq!(character.to_global_usv_index(), i);
    }
}

#[test]
fn inherited_secret_retracts_text_runs_and_author_metadata() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "private value");
    tree.node_mut(input)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.label = Some("private label".into());
                node.description = Some("private description".into());
                node.test_id = Some("private id".into());
            })))
        })
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &tree, root, &mut text);
    assert!(
        !node(&first, access_id(&bridge, input))
            .children()
            .is_empty()
    );

    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::SECRET;
            })))
        })
        .unwrap();
    let redacted = update(&mut bridge, &tree, root, &mut text);
    let input_node = node(&redacted, access_id(&bridge, input));
    assert_eq!(input_node.role(), Role::PasswordInput);
    assert!(input_node.children().is_empty() && input_node.text_selection().is_none());
    assert_eq!(
        (
            input_node.label(),
            input_node.value(),
            input_node.description(),
            input_node.author_id()
        ),
        (None, None, None, None)
    );
    assert!(!input_node.supports_action(Action::SetValue));
    let action = request(
        &bridge,
        input,
        Action::SetValue,
        Some(ActionData::Value("replacement".into())),
    );
    assert_eq!(bridge.action(&mut tree, action), ActionResult::Ignored);
}

#[test]
fn dispatches_programmatic_actions_and_protects_ime_preedit() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let button = spawn_box(&mut tree);
    tree.append_child(root, button).unwrap();
    tree.set_click_action(button, Some(ActionId(9)));
    let input = spawn_input(&mut tree, root, "before");
    let binding = WriteBinding {
        path: PathId(5),
        commit: CommitPolicy::Blur,
    };
    tree.set_write_bindings(input, &[("value".into(), binding)]);
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &tree, root, &mut text);
    let ActionResult::Widget(widget_request) =
        bridge.action(&mut tree, request(&bridge, button, Action::Click, None))
    else {
        panic!("expected widget activation");
    };
    assert!(tree.pending_actions().is_empty());
    assert_eq!(widget_request.target, button);
    assert_eq!(widget_request.action, SemanticsActions::ACTIVATE);
    assert!(tree.activate_semantic(root, widget_request.target));
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            payload: None,
            source,
            action: ActionId(9),
            source_kind: ChangeSource::Programmatic,
            ..
        }] if *source == button
    ));
    assert_eq!(
        bridge.action(&mut tree, request(&bridge, input, Action::Focus, None)),
        ActionResult::Handled
    );
    assert_eq!(tree.focused(), Some(input));

    let preedit = |text: &str| InputEvent::ImePreedit {
        text: text.into(),
        selection_utf16: None,
    };
    let _ = tree.dispatch(root, preedit("編集中"), Default::default());
    let mark = tree.marked_range_utf16(input).unwrap();
    let set_value = |bridge: &Accessibility| {
        request(
            bridge,
            input,
            Action::SetValue,
            Some(ActionData::Value("after 🦀".into())),
        )
    };
    let selection = *node(&first, access_id(&bridge, input))
        .text_selection()
        .unwrap();
    for action in [
        set_value(&bridge),
        request(
            &bridge,
            input,
            Action::ReplaceSelectedText,
            Some(ActionData::Value("no".into())),
        ),
        request(
            &bridge,
            input,
            Action::SetTextSelection,
            Some(ActionData::SetTextSelection(selection)),
        ),
    ] {
        assert_eq!(bridge.action(&mut tree, action), ActionResult::Ignored);
    }
    assert_eq!(tree.marked_range_utf16(input), Some(mark));
    assert!(tree.pending_actions().is_empty());

    let _ = tree.dispatch(root, preedit(""), Default::default());
    assert_eq!(
        bridge.action(&mut tree, set_value(&bridge)),
        ActionResult::Ignored
    );
    update(&mut bridge, &tree, root, &mut text);
    assert_eq!(
        bridge.action(&mut tree, set_value(&bridge)),
        ActionResult::TextEdited(input)
    );
    let actions: Vec<_> = tree.drain_actions().collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { source, path, mode: EditMode::Absolute(value),
        phase: EditPhase::Commit, source_kind: ChangeSource::Programmatic, surface, channel: None, .. }]
        if *source == input && *path == binding.path && *surface == tree.surface_origin(root) && value.as_str() == Some("after 🦀"))
    );
    assert_eq!(
        bridge.action(
            &mut tree,
            request(
                &bridge,
                input,
                Action::SetTextSelection,
                Some(ActionData::SetTextSelection(selection))
            )
        ),
        ActionResult::Ignored
    );
}

#[test]
fn numeric_actions_validate_capabilities_and_publish_programmatic_binding_changes() {
    let mut tree = UiTree::new();
    let number = spawn_box(&mut tree);
    tree.node_mut(number)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(SemanticsRole::SpinButton).with(
                |node| {
                    node.actions = SemanticsActions::INCREMENT;
                    node.numeric = Some(SemanticsNumeric {
                        value: 9.0,
                        min: 0.0,
                        max: 10.0,
                        step: 2.0,
                    });
                },
            )))
        })
        .unwrap();
    tree.set_write_bindings(
        number,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit: CommitPolicy::Enter,
            },
        )],
    );
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &tree, number, &mut text);
    let projected = node(&first, access_id(&bridge, number));
    assert_eq!(projected.numeric_value(), Some(9.0));
    assert!(!projected.supports_action(Action::Decrement));
    assert_eq!(
        bridge.action(&mut tree, request(&bridge, number, Action::Decrement, None)),
        ActionResult::Ignored
    );
    let invalid = request(
        &bridge,
        number,
        Action::SetValue,
        Some(ActionData::NumericValue(f64::NAN)),
    );
    assert_eq!(bridge.action(&mut tree, invalid), ActionResult::Ignored);
    let ActionResult::Widget(request) =
        bridge.action(&mut tree, request(&bridge, number, Action::Increment, None))
    else {
        panic!("expected numeric action");
    };
    assert_eq!(request.target, number);
    assert!(tree.edit_semantic_value(
        number,
        request.target,
        request.action,
        UiValue::F64(request.numeric.unwrap())
    ));
    assert!(
        matches!(tree.pending_actions(), [UiAction::SetPath { source, path: PathId(7),
        mode: EditMode::Absolute(UiValue::F64(10.0)), phase: EditPhase::Commit, source_kind: ChangeSource::Programmatic,
        surface, channel: None, .. }] if *source == number && *surface == tree.surface_origin(number))
    );
}

#[test]
fn spin_button_numeric_actions_do_not_follow_the_text_replacement_path() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "4");
    let spin = |numeric| fret_core::semantics::ControlSemantics {
        role: SemanticsRole::SpinButton,
        actions: SemanticsActions::INCREMENT | SemanticsActions::DECREMENT,
        numeric,
        ..Default::default()
    };
    tree.set_control_semantics(
        input,
        Some(spin(Some(SemanticsNumeric {
            value: 4.0,
            min: 0.0,
            max: 10.0,
            step: 2.0,
        }))),
    );
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
    for (action, capability, value) in [
        (Action::Increment, SemanticsActions::INCREMENT, 6.0),
        (Action::Decrement, SemanticsActions::DECREMENT, 2.0),
    ] {
        assert!(node(&first, access_id(&bridge, input)).supports_action(action));
        assert_eq!(
            bridge.action(&mut tree, request(&bridge, input, action, None)),
            ActionResult::Widget(SemanticActionRequest::new(
                &tree,
                input,
                capability,
                Some(value)
            ))
        );
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    &bridge,
                    input,
                    action,
                    Some(ActionData::NumericValue(value))
                )
            ),
            ActionResult::Ignored
        );
        assert_eq!(tree.text_edit(input).unwrap().draft(), "4");
    }
    assert!(tree.set_accessibility_focus(root, input));
    assert!(tree.set_text_selection_utf16(input, [0, 1]));
    update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
    assert_eq!(
        bridge.action(
            &mut tree,
            request(
                &bridge,
                input,
                Action::ReplaceSelectedText,
                Some(ActionData::Value("7".into()))
            )
        ),
        ActionResult::TextEdited(input)
    );
    assert_eq!(tree.text_edit(input).unwrap().draft(), "7");
    tree.set_control_semantics(input, Some(spin(None)));
    let mixed = update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
    let mixed = node(&mixed, access_id(&bridge, input));
    assert_eq!(mixed.numeric_value(), None);
    assert!(mixed.supports_action(Action::Increment));
    assert_eq!(
        bridge.action(&mut tree, request(&bridge, input, Action::Increment, None)),
        ActionResult::Widget(SemanticActionRequest::new(
            &tree,
            input,
            SemanticsActions::INCREMENT,
            None
        )),
    );
}

#[test]
fn password_projection_keeps_public_validation_without_text_actions() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "private value");
    let message = tree.spawn(
        NodeKind::Text("Use a longer password".into()),
        NodeStyle::default(),
    );
    tree.append_child(root, message).unwrap();
    tree.node_mut(input)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::TextInput).with(
            |node| {
                node.flags = SemanticsFlags::SECRET;
            },
        )))
        .unwrap();
    let mut feedback = fret_core::semantics::ControlSemantics {
        state: PseudoState::INVALID,
        ..Default::default()
    };
    feedback.properties_mut().required = Some(true);
    feedback.properties_mut().error_message = Some(message);
    tree.set_control_semantic_feedback(input, Some(feedback));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let projected = update(&mut bridge, &tree, root, &mut TextLayoutCache::new());
    let password = node(&projected, access_id(&bridge, input));
    assert_eq!(password.role(), Role::PasswordInput);
    assert!(password.is_required());
    assert_eq!(password.error_message(), Some(access_id(&bridge, message)));
    assert_eq!(password.invalid(), Some(accesskit::Invalid::True));
    assert_eq!(password.value(), None);
    assert!(!password.supports_action(Action::ReplaceSelectedText));
    assert!(!password.supports_action(Action::SetValue));
}

#[test]
fn external_controls_receive_validated_semantic_requests_without_write_bindings() {
    let mut tree = UiTree::new();
    let number = spawn_box(&mut tree);
    tree.node_mut(number)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(SemanticsRole::SpinButton).with(
                |node| {
                    node.actions = SemanticsActions::ACTIVATE
                        | SemanticsActions::SET_VALUE
                        | SemanticsActions::INCREMENT
                        | SemanticsActions::DECREMENT;
                    node.numeric = Some(SemanticsNumeric {
                        value: 6.0,
                        min: 0.0,
                        max: 10.0,
                        step: 1.0,
                    });
                },
            )))
        })
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &tree, number, &mut text);
    for (native, data, action, numeric) in [
        (Action::Click, None, SemanticsActions::ACTIVATE, None),
        (
            Action::Increment,
            None,
            SemanticsActions::INCREMENT,
            Some(7.0),
        ),
        (
            Action::Decrement,
            None,
            SemanticsActions::DECREMENT,
            Some(5.0),
        ),
        (
            Action::SetValue,
            Some(ActionData::NumericValue(12.0)),
            SemanticsActions::SET_VALUE,
            Some(10.0),
        ),
    ] {
        assert_eq!(
            bridge.action(&mut tree, request(&bridge, number, native, data)),
            ActionResult::Widget(SemanticActionRequest {
                target: number,
                semantics_id: tree.semantics_id(number),
                action,
                numeric
            },)
        );
    }
    assert!(tree.pending_actions().is_empty());
    assert_eq!(
        bridge.action(
            &mut tree,
            request(
                &bridge,
                number,
                Action::SetValue,
                Some(ActionData::NumericValue(f64::NAN))
            )
        ),
        ActionResult::Ignored
    );

    let modal = spawn_box(&mut tree);
    tree.open_layer(
        number,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    assert_eq!(
        bridge.action(&mut tree, request(&bridge, number, Action::Increment, None)),
        ActionResult::Ignored
    );
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn mapped_native_and_grafted_envelopes_use_content_scale_and_origin() {
    use fret_core::{UiScalePolicy, UiScaleSnap, layout::LayoutPass};

    for (policy, top) in [
        (
            UiScalePolicy::ContainAspect {
                reference: [320.0, 180.0],
            },
            75.0,
        ),
        (
            UiScalePolicy::MatchReference {
                reference: [320.0, 180.0],
                match_height: 0.0,
            },
            0.0,
        ),
    ] {
        let dpi = 1.5;
        let mapping = policy.resolve(
            [800.0, 600.0],
            dpi,
            1.0,
            UiScaleSnap::Continuous,
            Default::default(),
        );
        let mut tree = UiTree::new();
        let root = spawn_box(&mut tree);
        tree.layout(
            LayoutPass::new(mapping.into())
                .with_mapping(mapping)
                .for_root(root, Default::default()),
        );
        let mut text = TextLayoutCache::new();
        for tree_id in [TreeId::ROOT, TreeId(Uuid::from_u128(1))] {
            let mut bridge = Accessibility::default();
            bridge.set_active(true);
            let target = GraftTarget {
                tree_id,
                scale: f64::from(dpi),
            };
            let updates = bridge.update(&tree, root, &mut text, target);
            let native = &updates[0];
            assert_eq!(native.tree_id, TreeId::ROOT);
            assert_eq!(
                node(native, window_id(native)).transform(),
                Some(&Affine::new([2.5, 0.0, 0.0, 2.5, 0.0, top]))
            );
            let only_dpi_changed = GraftTarget {
                scale: 3.0,
                ..target
            };
            assert!(
                bridge
                    .update(&tree, root, &mut text, only_dpi_changed)
                    .is_empty()
            );
        }
    }
}

#[test]
fn native_root_grafts_a_logical_surface_before_focusing_it() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "floating");
    tree.set_focus(Some(input));
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let tree_id = TreeId(Uuid::from_u128(1));
    let target = GraftTarget {
        tree_id,
        scale: 2.0,
    };
    let [native, subtree, focus]: [TreeUpdate; 3] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    let native_root = window_id(&native);
    let window = node(&native, native_root);
    let &[graft] = window.children() else {
        panic!("expected a graft")
    };
    assert_eq!((native.tree_id, native.focus), (TreeId::ROOT, native_root));
    assert_eq!(window.role(), Role::Window);
    assert_eq!(window.transform(), Some(&Affine::scale(2.0)));
    assert_eq!(node(&native, graft).tree_id(), Some(tree_id));
    assert!(node(&native, graft).children().is_empty());
    assert_eq!(
        (subtree.tree_id, subtree.focus),
        (tree_id, access_id(&bridge, input))
    );
    assert_eq!(
        node(&subtree, window_id(&subtree)).children(),
        &[access_id(&bridge, root)]
    );
    assert_eq!((focus.tree_id, focus.focus), (TreeId::ROOT, graft));
    assert!(focus.tree.is_none() && focus.nodes.is_empty());
    let mut consumer = Tree::new(native, true);
    consumer.update_and_process_changes(subtree, &mut IgnoreChanges);
    assert_eq!(
        consumer.state().focus().unwrap().locate(),
        (native_root, TreeId::ROOT)
    );
    consumer.update_and_process_changes(focus, &mut IgnoreChanges);
    assert_eq!(
        consumer.state().focus().unwrap().locate(),
        (access_id(&bridge, input), tree_id)
    );

    tree.node_mut(input)
        .and_then(|mut node| node.set_bounds(Rect::new(4.0, 6.0, 80.0, 20.0)))
        .unwrap();
    let [delta]: [TreeUpdate; 1] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    assert_eq!(delta.tree_id, tree_id);
    assert!(delta.tree.is_none());
    assert!(contains(&bridge, &delta, input));
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    let [scaled]: [TreeUpdate; 1] = bridge
        .update(
            &tree,
            root,
            &mut text,
            GraftTarget {
                scale: 3.0,
                ..target
            },
        )
        .try_into()
        .unwrap();
    assert_eq!(scaled.tree_id, TreeId::ROOT);
    consumer.update_and_process_changes(scaled, &mut IgnoreChanges);
    let focused = consumer.state().focus().unwrap();
    assert_eq!(focused.locate(), (access_id(&bridge, input), tree_id));
    assert_eq!(
        focused.bounding_box(),
        Some(accesskit::Rect::new(12.0, 18.0, 252.0, 78.0))
    );

    let replacement_id = TreeId(Uuid::from_u128(2));
    let [new_native, new_subtree, new_focus]: [TreeUpdate; 3] = bridge
        .update(
            &tree,
            root,
            &mut text,
            GraftTarget {
                tree_id: replacement_id,
                scale: 2.0,
            },
        )
        .try_into()
        .unwrap();
    assert_eq!(new_native.focus, native_root);
    assert_eq!(node(&new_native, graft).tree_id(), Some(replacement_id));
    assert_eq!(new_subtree.tree_id, replacement_id);
    for update in [new_native, new_subtree, new_focus] {
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
    }
    assert_eq!(
        consumer.state().focus().unwrap().locate(),
        (access_id(&bridge, input), replacement_id)
    );
    let mut stale = request(&bridge, input, Action::Focus, None);
    stale.target_tree = tree_id;
    assert_eq!(bridge.action(&mut tree, stale), ActionResult::Ignored);
}

#[test]
fn a_declined_factory_does_not_advance_the_cursor_and_interrupted_grafts_rebuild() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let label = spawn_input(&mut tree, root, "initial");
    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let target = GraftTarget {
        tree_id: TreeId(Uuid::from_u128(2)),
        scale: 1.0,
    };
    let mut calls = 0;
    bridge.update_if_active(&tree, root, &mut text, target, |_| calls += 1);
    assert_eq!(calls, 1);

    calls = 0;
    bridge.update_if_active(&tree, root, &mut text, target, |produce| {
        calls += 1;
        if calls == 1 {
            let first = produce();
            assert_eq!(first.tree_id, TreeId::ROOT);
            assert!(first.tree.is_some());
        }
    });
    assert_eq!(calls, 2);
    tree.node_mut(label)
        .and_then(|mut node| node.set_text("latest"))
        .unwrap();
    let mut applied = Vec::new();
    bridge.update_if_active(&tree, root, &mut text, target, |produce| {
        applied.push(produce())
    });
    assert_eq!(
        applied
            .iter()
            .map(|update| update.tree_id)
            .collect::<Vec<_>>(),
        [TreeId::ROOT, target.tree_id, TreeId::ROOT]
    );
    assert_eq!(
        node(&applied[1], access_id(&bridge, label)).value(),
        Some("latest")
    );
    tree.node_mut(label)
        .and_then(|mut node| node.set_text("queued"))
        .unwrap();
    bridge.update_if_active(&tree, root, &mut text, target, |_| {});
    tree.node_mut(label)
        .and_then(|mut node| node.set_text("coalesced"))
        .unwrap();
    let [delta]: [TreeUpdate; 1] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    assert_eq!(
        node(&delta, access_id(&bridge, label)).value(),
        Some("coalesced")
    );
    bridge.update_if_active(&tree, root, &mut text, target, |_| {
        panic!("the accepted update advanced the cursor");
    });
}

#[test]
fn perspective_ancestor_projects_child_depth_and_clears_behind_horizon() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, button).unwrap();
    tree.node_mut(root)
        .unwrap()
        .set_bounds(fret_render::Rect::new(0.0, 0.0, 200.0, 200.0))
        .unwrap();
    tree.node_mut(button)
        .unwrap()
        .set_bounds(fret_render::Rect::new(60.0, 60.0, 20.0, 20.0))
        .unwrap();
    let mut perspective = fret_core::Transform2d {
        perspective: 100.0,
        ..Default::default()
    };
    tree.node_mut(root)
        .unwrap()
        .set_transform(perspective)
        .unwrap();
    let mut depth = fret_core::Transform2d {
        translate_z: 50.0,
        ..Default::default()
    };
    tree.node_mut(button).unwrap().set_transform(depth).unwrap();

    let mut text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let target = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let [initial]: [TreeUpdate; 1] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();

    let surface_rect = |update: &TreeUpdate, parent_id, child_id| {
        let parent_node = node(update, access_id(&bridge, parent_id));
        let child_node = node(update, access_id(&bridge, child_id));
        let composed = *parent_node
            .transform()
            .unwrap_or(&accesskit::Affine::IDENTITY)
            * *child_node
                .transform()
                .unwrap_or(&accesskit::Affine::IDENTITY);
        let b = child_node.bounds().unwrap();
        let p0 = composed * accesskit::Point::new(b.x0, b.y0);
        let p1 = composed * accesskit::Point::new(b.x1, b.y1);
        [p0.x, p0.y, p1.x - p0.x, p1.y - p0.y]
    };
    let projected = surface_rect(&initial, root, button);
    for (actual, expected) in projected.into_iter().zip([20.0, 20.0, 40.0, 40.0]) {
        assert!((actual - expected).abs() < 1e-3, "got {projected:?}");
    }

    // Move button past the camera horizon (z = 101 > perspective 100): bounds must collapse to empty.
    depth.translate_z = 101.0;
    tree.node_mut(button).unwrap().set_transform(depth).unwrap();
    let [behind]: [TreeUpdate; 1] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    let behind_bounds = node(&behind, access_id(&bridge, button)).bounds().unwrap();
    assert_eq!(
        (behind_bounds.width(), behind_bounds.height()),
        (0.0, 0.0),
        "behind-horizon node must not publish non-empty bounds"
    );

    // Changing ancestor perspective triggers incremental child update too.
    depth.translate_z = 50.0;
    tree.node_mut(button).unwrap().set_transform(depth).unwrap();
    let _ = bridge.update(&tree, root, &mut text, target);
    perspective.perspective = 200.0;
    tree.node_mut(root)
        .unwrap()
        .set_transform(perspective)
        .unwrap();
    let [rescaled]: [TreeUpdate; 1] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    let child_node = node(&rescaled, access_id(&bridge, button));
    let child_transform = *child_node
        .transform()
        .unwrap_or(&accesskit::Affine::IDENTITY);
    let b = child_node.bounds().unwrap();
    let p0 = child_transform * accesskit::Point::new(b.x0, b.y0);
    let p1 = child_transform * accesskit::Point::new(b.x1, b.y1);
    // With perspective=200 and z=50, w = 0.75 -> scale = 4/3 around (100, 100).
    let expected_x = 100.0 + (60.0 - 100.0) / 0.75;
    let expected_w = 20.0 / 0.75;
    assert!((p0.x - expected_x).abs() < 1e-2, "got {p0:?}..{p1:?}");
    assert!(
        (p1.x - p0.x - expected_w).abs() < 1e-2,
        "got {p0:?}..{p1:?}"
    );
}
