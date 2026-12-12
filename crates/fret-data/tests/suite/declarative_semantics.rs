use fret_core::{
    ActiveInputDevice, EventKind, FocusMode, InputEvent, NavDirection, NodeId, PseudoState, SeatId,
    UiAction, UiTree,
    behaviors::{FocusScope, Layer, LayerKind, NavTarget, NavTrap},
    layout::{LayoutPass, Length, ViewportMetrics},
    observe::SnapshotMode,
    semantics::{
        AriaCurrent, ControlSemantics, LiveRegion, SemanticsActions, SemanticsFlags, SemanticsNode,
        SemanticsRole,
    },
    text::TextEditConfig,
};
use fret_data::{
    DataStore, PathPrivacy, UiValue, parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint, patch_blueprint},
};

fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
}

fn reload(tree: &mut UiTree, store: &mut DataStore, mount: &mut MountedBlueprint, source: &str) {
    patch_blueprint(tree, store, mount, parse_blueprint(source).unwrap()).unwrap();
}

fn children<const N: usize>(tree: &UiTree, parent: NodeId) -> [NodeId; N] {
    tree.children(parent).try_into().unwrap()
}

fn editor(tree: &mut UiTree, node: NodeId) {
    tree.set_control_focus_mode(node, Some(FocusMode::All));
    tree.set_text_input(node, Some(TextEditConfig::default()));
}

fn semantics(tree: &mut UiTree, node: NodeId, semantics: SemanticsNode) {
    tree.node_mut(node)
        .unwrap()
        .set_semantics(Some(semantics))
        .unwrap();
}

fn observed(tree: &UiTree, node: NodeId) -> SemanticsNode {
    tree.snapshot(SnapshotMode::Public)
        .nodes
        .into_iter()
        .find(|entry| entry.id == node)
        .unwrap()
        .semantics
}

#[test]
fn decorative_group_clears_focus_and_reveals_the_same_subtree_on_reload() {
    let source = r#"@fret(1)
extern readonly hidden: Bool = "hidden"
extern readonly count: Int = "count"
export component Main() {
    col &group {
        when hidden { a11y: .decorative }
        text &child(f"Count {count}", w: 100px, h: 24px, hit: .opaque)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hidden = store.path("hidden");
    let count = store.path("count");
    assert!(store.set(hidden, false.into()));
    assert!(store.set(count, 1.into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [group, child] = ["group", "child"].map(|name| mounted.named_node(name).unwrap());
    tree.set_control_focus_mode(child, Some(FocusMode::All));
    for next in [true, false, true] {
        if next {
            assert!(tree.set_focus_in(root, child));
        } else {
            assert!(store.set(count, 2.into()));
        }
        assert!(store.set(hidden, next.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        for node in [group, child] {
            assert_eq!(
                tree.semantic_flags(node).contains(SemanticsFlags::HIDDEN),
                next
            );
        }
        assert_eq!(tree.set_focus_in(root, child), !next);
        let label = tree.semantic_node(child).unwrap();
        if next {
            assert_eq!(tree.focused(), None);
            assert!(label.actions.is_empty());
        } else {
            assert!(label.actions.contains(SemanticsActions::FOCUS));
            assert_eq!(label.label.as_deref(), Some("Count 2"));
        }
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
        assert_eq!(tree.bounds(child).unwrap().width, 100.0);
        assert!(tree.is_painted(child));
    }
    reload(
        &mut tree,
        &mut store,
        &mut mounted,
        &source.replace("when hidden { a11y: .decorative }", ""),
    );
    assert_eq!(tree.children(group), [child]);
    assert!(!tree.semantic_flags(child).contains(SemanticsFlags::HIDDEN));
    assert!(tree.set_focus_in(root, child));
}

#[test]
fn declarative_and_host_semantics_hide_independently() {
    let hidden =
        "@fret(1)\nexport component Main() { frame &target(size: 24px, a11y: .decorative) }";
    let shown = hidden.replace(", a11y: .decorative", "");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(hidden, &mut tree, &mut store);
    let root = mounted.root();
    let target = mounted.named_node("target").unwrap();
    tree.set_control_focus_mode(target, Some(FocusMode::All));
    let host = |tree: &mut UiTree, hidden| {
        semantics(
            tree,
            target,
            SemanticsNode::new(SemanticsRole::Button).with(|sem| {
                sem.label = Some("Host label".into());
                sem.flags.set(SemanticsFlags::HIDDEN, hidden);
            }),
        )
    };
    let check = |tree: &mut UiTree, hidden: bool| {
        assert_eq!(
            tree.semantic_flags(target).contains(SemanticsFlags::HIDDEN),
            hidden
        );
        assert_eq!(tree.eligibility(target).is_a11y_projected(), !hidden);
        assert_eq!(tree.set_focus_in(root, target), !hidden);
    };
    host(&mut tree, false);
    check(&mut tree, true);
    reload(&mut tree, &mut store, &mut mounted, &shown);
    assert_eq!(mounted.named_node("target"), Some(target));
    check(&mut tree, false);
    reload(&mut tree, &mut store, &mut mounted, hidden);
    assert_eq!(tree.focused(), None);
    host(&mut tree, true);
    reload(&mut tree, &mut store, &mut mounted, &shown);
    assert_eq!(mounted.named_node("target"), Some(target));
    assert_eq!(
        tree.semantic_node(target).unwrap().label.as_deref(),
        Some("Host label")
    );
    check(&mut tree, true);
    host(&mut tree, false);
    check(&mut tree, false);
}

#[test]
fn retained_a11y_visibility_clears_focus_until_both_sources_reveal_the_node() {
    let mut tree = UiTree::new();
    let mounted = mount(
        "@fret(1)\nexport component Main() { frame &group { text &entry(\"Entry\") } }",
        &mut tree,
        &mut DataStore::new(),
    );
    let root = mounted.root();
    let [group, entry] = ["group", "entry"].map(|name| mounted.named_node(name).unwrap());
    let exposed = |tree: &UiTree| {
        tree.snapshot(SnapshotMode::Public)
            .nodes
            .iter()
            .any(|node| node.id == entry)
    };
    editor(&mut tree, entry);
    assert!(tree.set_focus_in(root, entry));
    assert!(exposed(&tree));
    assert!(tree.set_aria_hidden(group, true));
    assert_eq!(tree.focused(), None);
    assert!(!exposed(&tree));
    assert!(tree.semantic_node(entry).unwrap().actions.is_empty());

    semantics(
        &mut tree,
        entry,
        SemanticsNode::new(SemanticsRole::TextInput).with(|sem| {
            sem.label = Some("Host label".into());
            sem.flags.insert(SemanticsFlags::HIDDEN);
        }),
    );
    assert!(tree.set_aria_hidden(group, false));
    assert!(!exposed(&tree));
    assert!(!tree.set_focus_in(root, entry));
    tree.node_mut(entry).unwrap().set_semantics(None).unwrap();
    assert_eq!(tree.children(group), [entry]);
    assert!(exposed(&tree));
    assert!(tree.set_focus_in(root, entry));
    assert!(
        observed(&tree, entry)
            .actions
            .contains(SemanticsActions::FOCUS)
    );
}

#[test]
fn decorative_when_recovers_when_disabled_and_data_conditions_clear() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let locked = store.path("locked");
    assert!(store.set(locked, false.into()));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly locked: Bool = "locked"
skin HideDisabled { when .disabled { a11y: .decorative } }
export component Main() {
    row {
        frame &button(size: 20px, skin: HideDisabled)
        frame &peer(size: 20px) { when locked { a11y: .decorative } }
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let [button, peer] = ["button", "peer"].map(|name| mounted.named_node(name).unwrap());
    let root = mounted.root();
    for node in [button, peer] {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    assert!(tree.set_focus_in(root, button));
    for hidden in [true, false] {
        tree.set_pseudo_state(button, PseudoState::DISABLED, hidden);
        assert!(store.set(locked, hidden.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        for node in [button, peer] {
            assert_eq!(
                tree.semantic_flags(node).contains(SemanticsFlags::HIDDEN),
                hidden
            );
            assert_eq!(tree.set_focus_in(root, node), !hidden);
        }
    }
}

#[test]
fn non_enum_role_and_cursor_are_rejected_by_the_canonical_compiler() {
    let mut accepted = Vec::new();
    for property in ["role", "cursor"] {
        for source in [
            format!("@fret(1)\nexport component Main() {{ frame({property}: true) }}"),
            format!(
                "@fret(1)\nskin Target {{ {property}: true }}\nexport component Main() {{ frame(skin: Target) }}"
            ),
        ] {
            match parse_blueprint(&source) {
                Ok(_) => accepted.push(source),
                Err(error) => assert!(
                    error.message.starts_with("E205:") && error.span.len > 0,
                    "{source}\n{error}"
                ),
            }
        }
    }
    assert!(accepted.is_empty(), "accepted {accepted:#?}");
}

#[test]
fn retained_current_metadata_distinguishes_false_from_absence() {
    let mut tree = UiTree::new();
    let mounted = mount(
        "@fret(1)\nexport component Main() { frame &page }",
        &mut tree,
        &mut DataStore::new(),
    );
    let node = mounted.named_node("page").unwrap();
    for current in [Some(AriaCurrent::True), Some(AriaCurrent::False), None] {
        semantics(
            &mut tree,
            node,
            SemanticsNode::default().with(|sem| sem.properties_mut().current = current),
        );
        assert_eq!(
            observed(&tree, node)
                .properties
                .and_then(|props| props.current),
            current
        );
    }
}

#[test]
fn retained_focus_modes_and_pointer_scope_survive_source_patch() {
    let source = r#"@fret(1)
export component Main() {
    col {
        frame &opener(size: 30px, hit: .opaque) { text("Open") }
        row &scope {
            frame &disabled(size: 20px, hit: .opaque)
            frame &pointer(size: 20px, hit: .opaque)
            frame &spoken(size: 20px)
            frame &keyboard(size: 20px)
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [opener, scope, disabled, pointer, spoken, keyboard] = [
        "opener", "scope", "disabled", "pointer", "spoken", "keyboard",
    ]
    .map(|name| mounted.named_node(name).unwrap());
    let modes = [
        FocusMode::None,
        FocusMode::Click,
        FocusMode::Accessibility,
        FocusMode::All,
    ];
    let nodes = [disabled, pointer, spoken, keyboard];
    for (node, mode) in nodes.into_iter().zip(modes) {
        tree.set_control_focus_mode(node, Some(mode));
    }
    tree.set_control_focus_mode(opener, Some(FocusMode::All));
    tree.set_focus_scope(
        scope,
        Some(FocusScope {
            trap: true,
            trap_pointer: true,
            return_focus: Some(opener),
            ..Default::default()
        }),
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
    assert_eq!(tree.hit_test(root, [5.0, 5.0]), Some(opener));
    assert!(tree.set_focus_in(root, pointer));
    assert!(tree.hit_test(root, [5.0, 5.0]).is_none());
    reload(
        &mut tree,
        &mut store,
        &mut mounted,
        &source.replace("Open", "Reopen"),
    );
    assert_eq!(mounted.named_node("pointer"), Some(pointer));
    assert_eq!(nodes.map(|id| tree.focus_mode(id)), modes);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
    assert_eq!(tree.focused(), Some(pointer));
    assert!(tree.hit_test(root, [5.0, 5.0]).is_none());
    tree.set_focus_scope(scope, None);
    assert_eq!(tree.focused(), Some(opener));
}

#[test]
fn focus_links_route_per_component_instance_and_trap_only_one_axis() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"@fret(1)
action confirm(String) = "confirm"
component Group() {
    row @focus(scope: .roving) {
        frame &entry(w: 30px, h: 22px) @focus(right: &destination)
        frame(w: 30px, h: 22px)
        frame &destination(w: 30px, h: 22px) @focus(left: .block)
    }
}
export component Main() {
    col {
        row &groups(gap: 20px) { Group(); Group() }
        frame &below(w: 160px, h: 22px)
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let [first, second] = children(&tree, mounted.named_node("groups").unwrap());
    let [first_entry, first_neighbor, first_destination] = children(&tree, first);
    let [second_entry, second_neighbor, second_destination] = children(&tree, second);
    let below = mounted.named_node("below").unwrap();
    let [one, two] = [SeatId(1), SeatId(2)];
    for node in [
        first_entry,
        first_neighbor,
        first_destination,
        second_entry,
        second_neighbor,
        second_destination,
        below,
    ] {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    tree.set_nav_trap(first, NavTrap::HORIZONTAL);
    tree.set_nav_trap(second, NavTrap::HORIZONTAL);
    tree.set_forward_focus(first, Some(NavTarget::Node(first_entry)));
    tree.set_forward_focus(second, Some(NavTarget::Node(second_entry)));
    let confirm = mounted.host_action("confirm").unwrap();
    for (destination, value) in [(first_destination, "first"), (second_destination, "second")] {
        tree.set_click_action(destination, Some(confirm));
        tree.set_event_argument(destination, Some(value.into()));
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 160.0])));
    let device = ActiveInputDevice::Gamepad;
    let navigate = |tree: &mut UiTree, seat, direction| {
        tree.dispatch(
            root,
            InputEvent::Navigate {
                direction,
                device,
                seat,
            },
            Default::default(),
        )
        .consumed
    };
    for (seat, scope, entry, destination) in [
        (one, first, first_entry, first_destination),
        (two, second, second_entry, second_destination),
    ] {
        assert!(tree.set_focus_for_seat(root, seat, scope));
        assert_eq!(tree.focused_for_seat(seat), Some(entry));
        assert!(navigate(&mut tree, seat, NavDirection::Right));
        assert_eq!(tree.focused_for_seat(seat), Some(destination));
        for direction in [NavDirection::Left, NavDirection::Right] {
            assert!(navigate(&mut tree, seat, direction));
            assert_eq!(tree.focused_for_seat(seat), Some(destination));
        }
        assert!(
            tree.dispatch(
                root,
                InputEvent::Confirm { device, seat },
                Default::default()
            )
            .consumed
        );
        assert_eq!(tree.input_activation(), Some(destination));
    }
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let mut transactions = Vec::new();
    assert_eq!(actions.len(), 2);
    for (action, expected) in actions.iter().zip([
        (one, first_destination, "first"),
        (two, second_destination, "second"),
    ]) {
        let UiAction::Trigger {
            seat,
            source,
            action,
            surface,
            tx,
            payload: Some(payload),
            ..
        } = action
        else {
            panic!("unexpected action {action:?}");
        };
        assert_eq!((*seat, *source, payload.as_str().unwrap()), expected);
        assert_eq!(*surface, tree.surface_origin(root));
        assert_eq!(store.action_interner().resolve(*action), Some("confirm"));
        transactions.push(*tx);
    }
    assert_ne!(transactions[0], transactions[1]);
    assert!(navigate(&mut tree, one, NavDirection::Down));
    assert_eq!(tree.focused_for_seat(one), Some(below));
    assert_eq!(tree.focused_for_seat(two), Some(second_destination));
}

#[test]
fn context_menu_uses_trigger_point_and_modal_scrim_covers_the_surface() {
    use fret_core::{
        PointerButton, PointerId,
        behaviors::{Placement, PlacementTarget},
        input::PointerPhase,
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Color, DrawCmd, DrawList, Rect};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"@fret(1)
action open_menu() = "open_menu"
export component Main() {
    col {
        frame &opener(w: 80px, h: 24px, hit: .opaque) { text("Context") }
        frame &menu(w: 80px, h: 32px)
        frame &dialog(w: 100px, h: 60px)
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let [opener, menu, dialog] =
        ["opener", "menu", "dialog"].map(|name| mounted.named_node(name).unwrap());
    let action = mounted.host_action("open_menu").unwrap();
    tree.set_event_actions(opener, &[(EventKind::ContextMenu, action)]);
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 180.0])));
    layout(&mut tree);
    let open_point = [37.0, 12.0];
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Secondary).at(PointerId::Mouse, open_point),
            Default::default()
        )
        .consumed
    );
    let published = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    let actions: Vec<_> = published.into_actions().collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, source, point: Some(point), .. }]
        if *source == opener && *point == open_point
            && store.action_interner().resolve(*action) == Some("open_menu")),
        "{actions:?}"
    );
    let point = tree.context_menu_point(root, opener).unwrap();
    assert_eq!(point, open_point);
    tree.open_layer(
        root,
        Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.placement = Some(Placement::default());
            layer.placement_target = Some(PlacementTarget::Point(point));
        }),
    )
    .unwrap();
    layout(&mut tree);
    assert_eq!(
        tree.layer_placement(menu).unwrap().target,
        PlacementTarget::Point(open_point)
    );
    assert_eq!(
        tree.visual_bounds(menu),
        Some(Rect::new(37.0, 12.0, 80.0, 32.0))
    );
    assert!(tree.close_layer(menu));
    let tint = Color::from_srgb8(0, 0, 0, 128);
    tree.open_layer(
        root,
        Layer::new(dialog, LayerKind::Modal).with(|layer| {
            layer.placement = Some(Placement::default());
            layer.placement_target = Some(PlacementTarget::ViewportCenter);
            layer.scrim_color = tint;
            layer.backdrop_blur = 6.0;
        }),
    )
    .unwrap();
    layout(&mut tree);
    assert_eq!(
        tree.visual_bounds(dialog),
        Some(Rect::new(70.0, 60.0, 100.0, 60.0))
    );
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let viewport = Rect::new(0.0, 0.0, 240.0, 180.0);
    let blurs = draw
        .commands()
        .iter()
        .filter(|op| matches!(op, DrawCmd::BackdropBlur { .. }))
        .collect::<Vec<_>>();
    assert!(
        matches!(blurs.as_slice(), [DrawCmd::BackdropBlur { bounds, radius: 6.0, .. }] if *bounds == viewport)
    );
    assert!(draw.commands().iter().any(|op| matches!(op, DrawCmd::SdfQuad { bounds, fill, .. } if (*bounds, *fill) == (viewport, tint))));
}

#[test]
fn change_bound_editor_keeps_preedit_on_flush_and_retires_it_on_external_update() {
    let source = r#"@fret(1)
extern draft: String = "draft"
export component Main() { text &editor(value <=> draft using .change, w: 140px, h: 24px) }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let draft = store.path("draft");
    assert!(store.set(draft, "old".into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let entry = mounted.named_node("editor").unwrap();
    assert_eq!(mounted.write_binding(entry, "value").unwrap().path, draft);
    editor(&mut tree, entry);
    assert!(tree.set_focus_in(root, entry));
    assert!(tree.set_text_selection_utf16(entry, [0, 3]));
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "界".into(),
                selection_utf16: None
            },
            Default::default()
        )
        .consumed
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.marked_range_utf16(entry).is_some());
    assert_eq!(tree.text_edit(entry).unwrap().draft(), "界");
    assert_eq!(store.get(draft).and_then(UiValue::as_str), Some("old"));

    assert!(store.set(draft, "new from host".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_edit(entry).unwrap().draft(), "new from host");
    assert_eq!(tree.marked_range_utf16(entry), None);
    assert!(
        !tree
            .dispatch(
                root,
                InputEvent::TextCommit("遅".into()),
                Default::default()
            )
            .consumed
    );
}

#[test]
fn retained_editor_hints_disclosure_and_live_regions_update_and_reset() {
    let source = r#"@fret(1)
extern initial: String = "initial"
export component Main() {
    col {
        text &entry(value <=> initial using .change, w: 120px, h: 24px, overflow: .clip)
        frame &disclosure(size: 20px)
        text &status("Saved")
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("initial");
    assert!(store.set(value, "initial".into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [entry, disclosure, status] =
        ["entry", "disclosure", "status"].map(|name| mounted.named_node(name).unwrap());
    editor(&mut tree, entry);
    let update = |tree: &mut UiTree, masked, hint: &str, test_id: &str, live| {
        semantics(
            tree,
            entry,
            SemanticsNode::new(SemanticsRole::TextInput).with(|sem| {
                sem.placeholder = Some(hint.into());
                sem.test_id = Some(test_id.into());
                sem.flags.set(SemanticsFlags::SECRET, masked);
            }),
        );
        tree.set_control_semantics(
            disclosure,
            Some(ControlSemantics {
                role: SemanticsRole::Button,
                owned: PseudoState::OPEN,
                state: if masked {
                    PseudoState::OPEN
                } else {
                    PseudoState::empty()
                },
                ..Default::default()
            }),
        );
        semantics(
            tree,
            status,
            SemanticsNode::new(SemanticsRole::Status).with(|sem| sem.live = live),
        );
    };
    update(
        &mut tree,
        false,
        "Type a value",
        "field",
        Some(LiveRegion::Polite),
    );
    let public = tree.semantic_node(entry).unwrap();
    assert_eq!(
        (public.placeholder.as_deref(), public.test_id.as_deref()),
        (Some("Type a value"), Some("field"))
    );
    assert!(
        tree.semantic_flags(disclosure)
            .contains(SemanticsFlags::COLLAPSED)
    );
    assert_eq!(
        tree.semantic_node(status).unwrap().live,
        Some(LiveRegion::Polite)
    );

    update(
        &mut tree,
        true,
        "Type again",
        "new-field",
        Some(LiveRegion::Assertive),
    );
    let masked = tree.semantic_node(entry).unwrap();
    assert!(masked.flags.contains(SemanticsFlags::SECRET));
    assert_eq!(
        (masked.placeholder, masked.value, masked.test_id),
        (None, None, None)
    );
    assert!(tree.set_focus_in(root, entry));
    assert!(
        tree.dispatch(
            root,
            InputEvent::TextCommit("private".into()),
            Default::default()
        )
        .consumed
    );
    assert!(tree.text_edit(entry).unwrap().draft().contains("private"));
    assert!(tree.pending_actions().is_empty());
    assert_eq!(store.privacy(value), Some(PathPrivacy::Public));
    assert_eq!(store.get(value).and_then(UiValue::as_str), Some("initial"));
    assert!(
        tree.semantic_flags(disclosure)
            .contains(SemanticsFlags::EXPANDED)
    );
    assert_eq!(
        tree.semantic_node(status).unwrap().live,
        Some(LiveRegion::Assertive)
    );

    for node in [entry, status] {
        tree.node_mut(node).unwrap().set_semantics(None).unwrap();
    }
    tree.set_control_semantics(disclosure, None);
    reload(
        &mut tree,
        &mut store,
        &mut mounted,
        &source.replace("value <=> initial using .change", "\"initial\""),
    );
    assert_eq!(mounted.named_node("entry"), Some(entry));
    let public = tree.semantic_node(entry).unwrap();
    assert!(!public.flags.contains(SemanticsFlags::SECRET));
    assert_eq!((public.placeholder, public.test_id), (None, None));
    assert!(
        !tree
            .semantic_flags(disclosure)
            .intersects(SemanticsFlags::EXPANDED | SemanticsFlags::COLLAPSED)
    );
    assert_eq!(tree.semantic_node(status).unwrap().live, None);
    assert!(mounted.write_binding(entry, "value").is_none());
}

#[test]
fn controller_semantics_override_base_labels_and_restore_on_removal() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        r#"@fret(1)
export component Main() { frame &meter(w: 80px, h: 20px) }
"#,
        &mut tree,
        &mut store,
    );
    let meter = mounted.named_node("meter").unwrap();
    tree.set_control_focus_mode(meter, Some(FocusMode::All));
    semantics(
        &mut tree,
        meter,
        SemanticsNode::new(SemanticsRole::Status).with(|sem| {
            sem.label = Some("Default meter".into());
            sem.description = Some("Range 0 to 10".into());
        }),
    );
    for label in [Some("Authored meter"), Some("Updated meter"), None] {
        tree.set_control_semantics(
            meter,
            Some(ControlSemantics {
                role: SemanticsRole::Slider,
                label: label.map(Into::into),
                owned: PseudoState::INVALID,
                state: PseudoState::INVALID,
                actions: SemanticsActions::SET_VALUE,
                ..Default::default()
            }),
        );
        let sem = tree.semantic_node(meter).unwrap();
        assert_eq!(sem.role, SemanticsRole::Slider);
        assert_eq!(sem.label.as_deref(), label.or(Some("Default meter")));
        assert_eq!(sem.description.as_deref(), Some("Range 0 to 10"));
        assert!(
            sem.actions
                .contains(SemanticsActions::SET_VALUE | SemanticsActions::FOCUS)
        );
        assert!(sem.flags.contains(SemanticsFlags::INVALID));
    }
    tree.set_control_semantics(meter, None);
    let sem = observed(&tree, meter);
    assert_eq!(sem.role, SemanticsRole::Status);
    assert_eq!(sem.label.as_deref(), Some("Default meter"));
    assert!(!sem.flags.contains(SemanticsFlags::INVALID));
    assert!(!sem.actions.contains(SemanticsActions::SET_VALUE));
}

#[test]
fn modal_autofocus_skips_disabled_targets_and_accepts_explicit_override() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        r#"@fret(1)
export component Main() {
    col {
        frame &opener(size: 20px)
        col &dialog {
            frame &cancel(size: 20px)
            frame &disabled(size: 20px)
            text &title("Title", w: 90px, h: 20px)
        }
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let surface = mounted.root();
    let [dialog, cancel, disabled, title] =
        ["dialog", "cancel", "disabled", "title"].map(|name| mounted.named_node(name).unwrap());
    for node in [cancel, disabled, title] {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    editor(&mut tree, title);
    tree.set_pseudo_state(disabled, PseudoState::DISABLED, true);
    for target in [disabled, title] {
        tree.node_mut(target)
            .unwrap()
            .edit_style(|style| style.autofocus = true)
            .unwrap();
    }
    tree.open_layer(surface, Layer::new(dialog, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused(), Some(title));
    assert!(tree.is_text_editing(title));
    assert!(tree.close_layer(dialog));
    tree.open_layer(
        surface,
        Layer::new(dialog, LayerKind::Modal).with(|layer| layer.initial_focus = Some(cancel)),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(cancel));
}

#[test]
fn retained_relations_follow_component_instances_and_keyed_rows() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let list = |keys: [i64; 2]| UiValue::List(keys.into_iter().map(UiValue::I64).collect());
    assert!(store.set(rows, list([1, 2])));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly rows: List<Int> = "rows"
component Field(label: String) {
    row {
        text("Entry")
        text(label)
        text("Hint")
        slot
    }
}
export component Main() {
    col &fields {
        text &outer("Outer caption")
        Field(label: "Left") { fill { text &projected("Projected") } }
        Field(label: "Right")
        for item in rows key item { Field(label: f"Row {item}") }
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let fields = mounted.named_node("fields").unwrap();
    let [outer, left, right, first, second] = children(&tree, fields);
    let mut linked = Vec::new();
    for field in [left, right, first, second] {
        let [entry, label, hint] = tree.children(field)[..3].try_into().unwrap();
        editor(&mut tree, entry);
        tree.set_control_semantics(
            entry,
            Some(ControlSemantics {
                role: SemanticsRole::TextInput,
                labelled_by: Some(label),
                described_by: Some(hint),
                ..Default::default()
            }),
        );
        linked.push((entry, label, hint));
    }
    let projected = tree.children(left)[3];
    tree.set_control_semantics(
        projected,
        Some(ControlSemantics {
            labelled_by: Some(outer),
            ..Default::default()
        }),
    );
    let other = mount(
        "@fret(1)\nexport component Main() { text &other(\"Other\") }",
        &mut tree,
        &mut store,
    );
    let other = other.named_node("other").unwrap();
    let check = |tree: &UiTree| {
        for &(entry, label, hint) in &linked {
            let sem = observed(tree, entry);
            assert_eq!(
                (sem.labelled_by, sem.described_by),
                (Some(label), Some(hint))
            );
        }
        assert_eq!(observed(tree, projected).labelled_by, Some(outer));
        assert_eq!(observed(tree, other).labelled_by, None);
    };
    check(&tree);
    assert!(store.set(rows, list([2, 1])));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(&tree.children(fields)[3..], [second, first]);
    check(&tree);
}

#[test]
fn relation_lists_promote_the_next_target_when_a_branch_hides() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.path("show");
    assert!(store.set(show, true.into()));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly show: Bool = "show"
export component Main() {
    col {
        text &entry("Entry")
        text &primary("Name")
        text &heading("Contact")
        if show { text &hint("Use your legal name") }
        text &error("Name is required")
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let [entry, primary, heading, hint, error] = ["entry", "primary", "heading", "hint", "error"]
        .map(|name| mounted.named_node(name).unwrap());
    semantics(
        &mut tree,
        entry,
        SemanticsNode::default().with(|sem| {
            assert!(sem.set_labelled_by_targets([primary, heading, primary]));
            assert!(sem.set_described_by_targets([hint, error, hint]));
        }),
    );
    let semantic = observed(&tree, entry);
    assert!(semantic.labelled_by_targets().eq([primary, heading]));
    assert!(semantic.described_by_targets().eq([hint, error]));
    assert!(store.set(show, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let semantic = observed(&tree, entry);
    assert_eq!(semantic.described_by, Some(error));
    assert!(semantic.described_by_targets().eq([error]));
}

#[test]
fn retained_links_follow_target_lifetimes_and_source_reload() {
    let source = r#"@fret(1)
export component Main() {
    col {
        text &entry("Entry")
        text &first("First")
        text &second("Second")
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let [entry, first, second] =
        ["entry", "first", "second"].map(|name| mounted.named_node(name).unwrap());
    for target in [first, second] {
        tree.set_control_semantics(
            entry,
            Some(ControlSemantics {
                role: SemanticsRole::TextInput,
                labelled_by: Some(target),
                ..Default::default()
            }),
        );
        assert_eq!(observed(&tree, entry).labelled_by, Some(target));
    }
    let replacement = source.replace("text &second(\"Second\")", "");
    reload(&mut tree, &mut store, &mut mounted, &replacement);
    assert_eq!(mounted.named_node("entry"), Some(entry));
    assert_eq!(observed(&tree, entry).labelled_by, None);
    assert!(tree.kind(second).is_none());
    tree.set_control_semantics(
        entry,
        Some(ControlSemantics {
            role: SemanticsRole::TextInput,
            described_by: Some(first),
            ..Default::default()
        }),
    );
    assert_eq!(observed(&tree, entry).described_by, Some(first));
    assert!(tree.remove_subtree(first));
    assert_eq!(observed(&tree, entry).described_by, None);
}

#[test]
fn reactive_role_label_and_invalid_state_update_semantics_and_cascade() {
    let source = r#"@fret(1)
extern readonly name: String = "name"
extern readonly invalid: Bool = "invalid"
skin Entry {
    when .invalid { border_width: 2px }
    when .invalid && .focused && .selected { border_width: 4px }
}
export component Main() {
    text &entry("Value", w: 130px, h: 24px, skin: Entry, aria_label: name, aria_invalid: invalid, role: invalid ? .spinbutton : .textbox)
        @visual_from(&entry, .invalid, .selected)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let name = store.path("name");
    let invalid = store.path("invalid");
    assert!(store.set(name, "Decrease roughness".into()));
    assert!(store.set(invalid, true.into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let entry = mounted.named_node("entry").unwrap();
    editor(&mut tree, entry);
    tree.set_pseudo_state(entry, PseudoState::INVALID, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    let sem = tree.semantic_node(entry).unwrap();
    assert_eq!(sem.role, SemanticsRole::SpinButton);
    assert_eq!(sem.label.as_deref(), Some("Decrease roughness"));
    assert!(sem.flags.contains(SemanticsFlags::INVALID));
    assert_eq!(tree.style(entry).unwrap().border_width, 2.0);
    assert!(tree.set_focus_in(mounted.root(), entry));
    tree.set_pseudo_state(entry, PseudoState::SELECTED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().border_width, 4.0);

    assert!(store.set(name, "Adjust roughness".into()));
    assert!(store.set(invalid, false.into()));
    tree.set_pseudo_state(entry, PseudoState::INVALID, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    let sem = tree.semantic_node(entry).unwrap();
    assert_eq!(sem.role, SemanticsRole::TextInput);
    assert_eq!(sem.label.as_deref(), Some("Adjust roughness"));
    assert!(!sem.flags.contains(SemanticsFlags::INVALID));
    assert!(
        tree.pseudo_state(entry)
            .contains(PseudoState::SELECTED | PseudoState::FOCUSED)
    );
    assert_eq!(tree.style(entry).unwrap().border_width, 0.0);
}

#[test]
fn visual_when_reads_focus_source_and_independent_controller_bits() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"@fret(1)
export component Main() {
    col &form @visual_from(&entry, .focused) {
        when .focused { w: 120px }
        text &entry("Value", w: 60px, h: 20px) @visual_from(&signal, .indeterminate, .open) {
            when .disabled { opacity: 0.25 }
            when .readonly && .indeterminate && .open { border_width: 5px }
        }
        frame &signal(size: 10px)
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let [form, entry, signal] =
        ["form", "entry", "signal"].map(|name| mounted.named_node(name).unwrap());
    editor(&mut tree, entry);
    assert!(tree.set_focus_in(mounted.root(), entry));
    mounted.flush(&mut tree, &mut store).unwrap();
    let width = |tree: &UiTree| tree.style(form).unwrap().w;
    assert_eq!(
        width(&tree),
        Some(fret_core::layout::AxisSizing::Fixed(Length::Px(120.0)))
    );
    tree.set_pseudo_state(form, PseudoState::DISABLED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().opacity, 0.25);
    assert_eq!(width(&tree), None);
    tree.set_pseudo_state(form, PseudoState::DISABLED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().opacity, 1.0);

    let states = [
        (entry, PseudoState::READ_ONLY),
        (signal, PseudoState::INDETERMINATE),
        (signal, PseudoState::OPEN),
    ];
    for (node, bit) in states {
        tree.set_pseudo_state(node, bit, true);
    }
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().border_width, 5.0);
    for (node, bit) in states {
        tree.set_pseudo_state(node, bit, false);
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.style(entry).unwrap().border_width, 0.0);
        tree.set_pseudo_state(node, bit, true);
    }
}

#[test]
fn skin_semantics_compose_with_host_relations_and_local_cursor_state() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"@fret(1)
skin Gauge {
    role: .meter
    aria_label: "50%"
    when .hover { cursor: .not_allowed }
}
export component Main() {
    col {
        text &label("Caption")
        text &hint("Value is invalid")
        frame &gauge(w: 40px, h: 20px, skin: Gauge)
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let [label, hint, gauge] =
        ["label", "hint", "gauge"].map(|name| mounted.named_node(name).unwrap());
    let host = |tree: &mut UiTree, description| {
        let mut authored = tree.authored_semantics(gauge).cloned().unwrap();
        authored.labelled_by = Some(label);
        authored.described_by = description;
        semantics(tree, gauge, authored);
    };
    host(&mut tree, None);
    let sem = observed(&tree, gauge);
    assert_eq!(sem.labelled_by, Some(label));
    assert_eq!(sem.label.as_deref(), Some("50%"));
    assert_eq!(sem.described_by, None);
    assert_eq!(sem.role, SemanticsRole::Meter);
    host(&mut tree, Some(hint));
    tree.set_pseudo_state(gauge, PseudoState::HOVERED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(observed(&tree, gauge).described_by, Some(hint));
    assert_eq!(
        tree.style(gauge).unwrap().cursor,
        Some(fret_core::CursorIcon::NotAllowed)
    );
}

#[test]
fn retained_value_text_and_error_message_follow_liveness_and_clear_on_retirement() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.path("show");
    assert!(store.set(show, false.into()));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly show: Bool = "show"
export component Main() {
    col {
        frame &meter(size: 20px)
        text &field("Value")
        if show { text &error("A value is required") }
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let [meter, field] = ["meter", "field"].map(|name| mounted.named_node(name).unwrap());
    assert!(mounted.named_node("error").is_none());
    editor(&mut tree, field);
    let set_value = |tree: &mut UiTree, value: &str| {
        semantics(
            tree,
            meter,
            SemanticsNode::new(SemanticsRole::Meter).with(|sem| {
                sem.properties_mut().valuetext = Some(value.into());
            }),
        )
    };
    semantics(
        &mut tree,
        field,
        SemanticsNode::default().with(|sem| {
            let props = sem.properties_mut();
            props.required = Some(true);
        }),
    );
    set_value(&mut tree, "Low");
    assert_eq!(
        observed(&tree, meter)
            .properties
            .unwrap()
            .valuetext
            .as_deref(),
        Some("Low")
    );
    assert_eq!(
        observed(&tree, field).properties.unwrap().error_message,
        None
    );
    assert!(store.set(show, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let error = mounted.named_node("error").unwrap();
    let mut authored = tree.authored_semantics(field).cloned().unwrap();
    authored.properties_mut().error_message = Some(error);
    semantics(&mut tree, field, authored);
    set_value(&mut tree, "High");
    assert_eq!(
        observed(&tree, meter)
            .properties
            .unwrap()
            .valuetext
            .as_deref(),
        Some("High")
    );
    assert_eq!(
        observed(&tree, field).properties.unwrap().error_message,
        Some(error)
    );
    assert!(tree.remove_subtree(error));
    assert_eq!(
        observed(&tree, field).properties.unwrap().error_message,
        None
    );
    for node in [meter, field] {
        tree.node_mut(node).unwrap().set_semantics(None).unwrap();
        assert!(observed(&tree, node).properties.is_none());
    }
}

#[test]
fn reload_preserves_controller_semantics_until_the_control_is_removed() {
    let source = r#"@fret(1)
export component Main() {
    col {
        frame &gauge(w: 80px, h: 20px)
        text &caption("Before")
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let gauge = mounted.named_node("gauge").unwrap();
    tree.set_control_focus_mode(gauge, Some(FocusMode::All));
    tree.set_control_semantics(
        gauge,
        Some(ControlSemantics {
            role: SemanticsRole::Slider,
            label: Some("Default meter".into()),
            description: Some("Controller state".into()),
            actions: SemanticsActions::SET_VALUE,
            ..Default::default()
        }),
    );
    let edited = source.replace("Before", "After");
    reload(&mut tree, &mut store, &mut mounted, &edited);
    assert_eq!(mounted.named_node("gauge"), Some(gauge));
    assert_eq!(tree.focus_mode(gauge), FocusMode::All);
    let sem = observed(&tree, gauge);
    assert_eq!(sem.role, SemanticsRole::Slider);
    assert_eq!(sem.label.as_deref(), Some("Default meter"));
    assert_eq!(sem.description.as_deref(), Some("Controller state"));
    assert!(sem.actions.contains(SemanticsActions::SET_VALUE));

    let replacement = edited.replace(
        "frame &gauge(w: 80px, h: 20px)",
        "text &replacement(\"Plain text\")",
    );
    reload(&mut tree, &mut store, &mut mounted, &replacement);
    assert!(tree.kind(gauge).is_none());
    let replacement = mounted.named_node("replacement").unwrap();
    assert_eq!(tree.focus_mode(replacement), FocusMode::None);
    let sem = observed(&tree, replacement);
    assert_eq!(sem.role, SemanticsRole::Text);
    assert_eq!(sem.label.as_deref(), Some("Plain text"));
    assert!(!sem.actions.contains(SemanticsActions::SET_VALUE));
}

#[test]
fn visual_from_projects_container_focus_within_and_binds_visual_attrs() {
    let source = r#"@fret(1)
export component Main() {
    col {
        row &container(w: 200px, h: 32px) {
            button &first(w: 40px, h: 20px)
            button &sibling(w: 40px, h: 20px, opacity: 0.0)
                @visual_from(&container, .focused, .focus_visible) {
                when .focus_visible { opacity: 1.0 }
            }
        }
        button &outside(w: 40px, h: 20px)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [first, sibling, outside] =
        ["first", "sibling", "outside"].map(|name| mounted.named_node(name).unwrap());
    assert_eq!(tree.style(sibling).unwrap().opacity, 0.0);
    assert_eq!(tree.state_attr(sibling, "data-visual-focus-within"), None);
    assert_eq!(
        tree.state_attr(sibling, "data-visual-focus-visible-within"),
        None
    );

    let _ = tree.dispatch(
        root,
        fret_core::input::InputEvent::Confirm {
            device: fret_core::input::ActiveInputDevice::Gamepad,
            seat: fret_core::SeatId::PRIMARY,
        },
        Default::default(),
    );
    assert!(tree.navigate_focus_for_seat(root, fret_core::SeatId::PRIMARY, first));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(sibling).unwrap().opacity, 1.0);
    assert_eq!(
        tree.state_attr(sibling, "data-visual-focus-within"),
        Some("true")
    );
    assert_eq!(
        tree.state_attr(sibling, "data-visual-focus-visible-within"),
        Some("true")
    );

    assert!(tree.set_focus_in(root, outside));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(sibling).unwrap().opacity, 0.0);
    assert_eq!(tree.state_attr(sibling, "data-visual-focus-within"), None);
    assert_eq!(
        tree.state_attr(sibling, "data-visual-focus-visible-within"),
        None
    );
}
