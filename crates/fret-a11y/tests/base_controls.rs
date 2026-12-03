use accesskit::{NodeId as AccessId, Role, Toggled, TreeId};
use accesskit_consumer::Tree;
use fret_a11y::{Accessibility, GraftTarget};
use fret_base::{BaseRuntime, ControlEvent, ControlInput};
use fret_core::{
    ChangeSource, SeatId, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions},
    text::TextLayoutCache,
};
use fret_data::{DataStore, parse_blueprint};

#[test]
fn independent_skin_projects_control_roles_values_and_focus() {
    let source = r#"
template PaperMachine {
    box flex-direction=column {
        toggle default-value=#false {
            box { text "Relay" id=reed part=trigger checked=#true; }
        }
        tabs default-value=ink {
            box part=strip {
                text "Ink" id=amber part=tab item-key=ink
                text "Wax" id=alder part=tab item-key=wax
            }
            box {
                text "Inkwell" id=inkwell part=panel item-key=ink
                text "Seal" id=seal part=panel item-key=wax
            }
        }
        drag_number default-value=10 min=0 max=100 step=2 {
            box { text_input id=etch part=input aria-label="Gauge"; }
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "PaperMachine",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let node = |key| {
        mount
            .live_nodes()
            .find(|&node| tree.key(node) == Some(key))
            .unwrap()
    };
    let [toggle, selected, panel, hidden, editor] =
        ["reed", "alder", "seal", "inkwell", "etch"].map(node);
    let viewport = ViewportMetrics::new([280.0, 220.0]);
    tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
    for target in [toggle, selected] {
        assert!(
            runtime
                .handle(
                    &mut tree,
                    &mut store,
                    root,
                    ControlInput {
                        target,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Keyboard,
                        event: ControlEvent::Activate,
                    }
                )
                .is_some()
        );
    }
    let request = SemanticActionRequest::new(&tree, editor, SemanticsActions::INCREMENT, None);
    assert!(
        runtime
            .dispatch_semantic(&mut tree, &mut store, root, SeatId::PRIMARY, request)
            .is_some()
    );
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, selected));
    tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [update]: [_; 1] = bridge
        .update(
            &tree,
            root,
            &mut text,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        )
        .try_into()
        .unwrap();
    let consumer = Tree::new(update, true);
    let nodes = consumer.state();
    let access_id = |node| AccessId(tree.semantics_id(node));
    let access = |node| {
        nodes
            .node_by_tree_local_id(access_id(node), TreeId::ROOT)
            .unwrap()
    };
    assert_eq!(access(toggle).role(), Role::Switch);
    assert_eq!(access(toggle).toggled(), Some(Toggled::True));
    assert_eq!(access(selected).role(), Role::Tab);
    assert_eq!(access(selected).is_selected(), Some(true));
    assert_eq!(
        access(selected)
            .controls()
            .map(|node| node.locate().0)
            .collect::<Vec<_>>(),
        [access_id(panel)]
    );
    assert_eq!(access(panel).role(), Role::TabPanel);
    assert!(
        nodes
            .node_by_tree_local_id(access_id(hidden), TreeId::ROOT)
            .is_none()
    );
    assert_eq!(access(editor).role(), Role::SpinButton);
    assert_eq!(access(editor).numeric_value(), Some(12.0));
    assert_eq!(access(editor).min_numeric_value(), Some(0.0));
    assert_eq!(access(editor).max_numeric_value(), Some(100.0));
    assert_eq!(nodes.focus().unwrap().locate().0, access_id(selected));
}
