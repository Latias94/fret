use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::{InputEvent, KeyCode, KeyStroke, Modifiers, NodeKind, UiTree, UiValue};
use fret_data::{DataStore, parse_blueprint};

#[test]
fn authored_tooltip_updates_in_place_and_retires_with_its_anchor() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let help = store.path("help");
    assert!(store.set(help, "Copy selection".into()));
    let mut mount = parse_blueprint(
        r#"
        template Main {
            box width=240 height=100 {
                box id=copy width=90 height=20 focusable=#true tooltip="{help}"
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap()
    .mount(&mut tree, &mut store, "Main", Default::default())
    .unwrap();
    let root = mount.root();
    let anchor = tree.find_by_key(root, "copy").unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])));
    let response = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    );
    assert!(response.consumed);
    assert_eq!(tree.focused(), Some(anchor));
    let content = tree.layers().paint_order_in(root).next().unwrap().root;
    assert_eq!(
        tree.kind(content),
        Some(&NodeKind::Text("Copy selection".into()))
    );

    assert!(store.set(help, "Copy current row".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.layers().contains(content));
    assert_eq!(
        tree.kind(content),
        Some(&NodeKind::Text("Copy current row".into()))
    );

    assert!(store.set(help, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!tree.layers().contains(content));
    assert!(tree.kind(content).is_none());

    assert!(store.set(help, "Copy cell".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.tick_tooltips(root, 0.0));
    let content = tree.layers().paint_order_in(root).next().unwrap().root;
    assert!(tree.remove_subtree(anchor));
    assert!(!tree.layers().contains(content));
    assert!(tree.kind(content).is_none());
}
